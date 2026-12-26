// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Textures and the raster formats no browser engine reads.
//!
//! [`probe`] is the one place that says whether a file can be decoded:
//! [`inspect`] turns its answer into [`AssetPreview::Texture`] and [`decode`]
//! runs the same answer, so the viewer never offers a preview it cannot draw
//! for a header it understood.

use super::{field, AssetInspection, AssetKind, AssetPreview, Source, HEAD_BYTES};

/// Longest side that is decoded; also the usual GPU limit.
const MAX_SIDE: u32 = 8192;
/// Most pixels decoded: 64 MiB of RGBA.
const MAX_PIXELS: u64 = 16_777_216;
const TGA_FOOTER: &[u8] = b"TRUEVISION-XFILE.\0";
/// The TGA footer: two offsets, then the signature.
const TAIL_BYTES: usize = 26;
pub(super) const ENDS_EARLY: &str = "The file ends before the picture does.";

/// The top mip of face 0, as straight-alpha RGBA rows from the top left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub(super) fn inspect(src: &mut Source, ext: &str) -> Option<AssetInspection> {
    let head = src.head().to_vec();
    if let Some(found) = undecodable(src, &head) {
        return Some(found);
    }
    let len = src.len();
    let tail = src.read_up_to(len.saturating_sub(TAIL_BYTES as u64), TAIL_BYTES);
    let found = probe(&head, &tail, len, ext)?;
    Some(match found.plan {
        Ok(_) => found.info.preview(AssetPreview::Texture),
        Err(_) => found.info,
    })
}

/// Decodes a texture for display. `ext` is needed only for TGA files that
/// predate the TGA footer. The error is a sentence for the person looking.
pub fn decode(bytes: &[u8], ext: &str) -> Result<Decoded, String> {
    let head = bytes.get(..bytes.len().min(HEAD_BYTES)).unwrap_or_default();
    let tail = bytes
        .get(bytes.len().saturating_sub(TAIL_BYTES)..)
        .unwrap_or_default();
    let ext = ext.to_ascii_lowercase();
    let plan = probe(head, tail, bytes.len() as u64, &ext)
        .ok_or("This texture format cannot be previewed.")?
        .plan?;
    let mut canvas = Canvas::new(plan.width, plan.height);
    match plan.layout {
        Layout::Tga(tga) => decode_tga(bytes, &tga, &mut canvas)?,
        Layout::Qoi { alpha } => decode_qoi(bytes, alpha, &mut canvas)?,
        Layout::Blocks { at, block, alpha } => {
            decode_blocks(bytes, at, block, &mut canvas)?;
            canvas.settle_alpha(alpha);
        }
        Layout::Masked { at, masked, alpha } => {
            decode_masked(bytes, at, &masked, &mut canvas)?;
            canvas.settle_alpha(alpha);
        }
        Layout::Pnm { at, depth, max } => decode_pnm(bytes, at, depth, max, &mut canvas)?,
        Layout::Hdr { at } => decode_hdr(bytes, at, &mut canvas)?,
    }
    Ok(Decoded {
        width: plan.width,
        height: plan.height,
        rgba: canvas.rgba,
    })
}

/// What a header says, and how to decode the file or why it is not decoded.
struct Probe {
    info: AssetInspection,
    plan: Result<Plan, String>,
}

struct Plan {
    width: u32,
    height: u32,
    layout: Layout,
}

enum Layout {
    Tga(Tga),
    Qoi {
        alpha: bool,
    },
    Blocks {
        at: usize,
        block: Block,
        alpha: Alpha,
    },
    Masked {
        at: usize,
        masked: Masked,
        alpha: Alpha,
    },
    Pnm {
        at: usize,
        depth: usize,
        max: u32,
    },
    Hdr {
        at: usize,
    },
}

/// What the file says its alpha channel holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Alpha {
    Straight,
    Premultiplied,
    Opaque,
}

fn probe(head: &[u8], tail: &[u8], len: u64, ext: &str) -> Option<Probe> {
    if head.starts_with(b"DDS ") {
        return Some(probe_dds(head, len));
    }
    if head.starts_with(b"qoif") {
        return Some(probe_qoi(head));
    }
    probe_hdr(head)
        .or_else(|| probe_pnm(head, len))
        .or_else(|| probe_tga(head, tail, len, ext))
}

fn texture(format: &str, mime: &str) -> AssetInspection {
    AssetInspection::new(AssetKind::Texture, format, mime)
}

fn dimensions(info: &mut AssetInspection, width: u32, height: u32, depth: u32) {
    if width == 0 {
        return;
    }
    // One-dimensional textures store a height of zero.
    let height = height.max(1);
    let mut text = format!("{width} × {height}");
    if depth > 1 {
        text.push_str(&format!(" × {depth}"));
    }
    info.fact("Dimensions", text);
}

fn count(info: &mut AssetInspection, label: &str, value: u32, least: u32) {
    if value >= least {
        info.fact(label, value.to_string());
    }
}

/// Checked before anything is allocated for the picture.
pub(super) fn check_size(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("The picture has no size.".into());
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!(
            "The picture is too large to preview ({width} × {height})."
        ));
    }
    Ok(())
}

/// `needed` bytes of pixels from `at` are all in a file of `len` bytes.
fn check_length(at: usize, needed: u64, len: u64) -> Result<(), String> {
    match (at as u64).checked_add(needed) {
        Some(end) if end <= len => Ok(()),
        _ => Err(ENDS_EARLY.into()),
    }
}

/// The picture being filled in. Writes outside it are dropped, which is what
/// block formats need at the right and bottom edges.
struct Canvas {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Canvas {
    /// The size has passed [`check_size`].
    fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width as usize, height as usize);
        Self {
            width,
            height,
            rgba: vec![0; width.saturating_mul(height).saturating_mul(4)],
        }
    }

    fn pixels(&self) -> usize {
        self.width.saturating_mul(self.height)
    }

    fn put(&mut self, x: usize, y: usize, colour: [u8; 4]) {
        if x < self.width && y < self.height {
            self.put_nth(y * self.width + x, colour);
        }
    }

    fn put_nth(&mut self, index: usize, colour: [u8; 4]) {
        let at = index.saturating_mul(4);
        if let Some(cell) = self.rgba.get_mut(at..at.saturating_add(4)) {
            cell.copy_from_slice(&colour);
        }
    }

    /// Makes the alpha channel straight, whatever the file stored.
    fn settle_alpha(&mut self, alpha: Alpha) {
        if alpha == Alpha::Straight {
            return;
        }
        for [r, g, b, a] in self.rgba.as_chunks_mut::<4>().0 {
            if alpha == Alpha::Opaque {
                *a = 255;
            } else if *a != 0 {
                let full = u32::from(*a);
                for channel in [r, g, b] {
                    let straight = (u32::from(*channel) * 255 + full / 2) / full;
                    *channel = straight.min(255) as u8;
                }
            }
        }
    }
}

/// Reads forward through the pixel data; `None` at the end of the file.
struct Bytes<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bytes<'a> {
    fn new(data: &'a [u8], at: usize) -> Self {
        Self { data, at }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let taken = self.data.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
}

// ---- TGA ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TgaPixel {
    /// Grey, or grey and alpha.
    Grey {
        alpha: bool,
    },
    /// 15 or 16 bits: `ARRRRRGG GGGBBBBB`.
    Rgb555 {
        alpha: bool,
    },
    Bgr,
    Bgra {
        alpha: bool,
    },
}

impl TgaPixel {
    fn new(bits: u8, alpha_bits: u8) -> Option<Self> {
        match (bits, alpha_bits) {
            (15 | 16, 0 | 1) => Some(Self::Rgb555 {
                alpha: bits == 16 && alpha_bits == 1,
            }),
            (24, 0) => Some(Self::Bgr),
            (32, 0 | 8) => Some(Self::Bgra {
                alpha: alpha_bits == 8,
            }),
            _ => None,
        }
    }

    fn bytes(self) -> usize {
        match self {
            Self::Grey { alpha } => 1 + usize::from(alpha),
            Self::Rgb555 { .. } => 2,
            Self::Bgr => 3,
            Self::Bgra { .. } => 4,
        }
    }

    fn read(self, raw: &[u8]) -> Option<[u8; 4]> {
        match (self, raw) {
            (Self::Grey { alpha: false }, &[v]) => Some([v, v, v, 255]),
            (Self::Grey { alpha: true }, &[v, a]) => Some([v, v, v, a]),
            (Self::Rgb555 { alpha }, &[low, high]) => {
                let v = u16::from_le_bytes([low, high]);
                let a = if alpha && v & 0x8000 == 0 { 0 } else { 255 };
                Some([widen5(v >> 10), widen5(v >> 5), widen5(v), a])
            }
            (Self::Bgr, &[b, g, r]) => Some([r, g, b, 255]),
            (Self::Bgra { alpha }, &[b, g, r, a]) => Some([r, g, b, if alpha { a } else { 255 }]),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Grey { alpha: false } => "8-bit greyscale",
            Self::Grey { alpha: true } => "8-bit greyscale with alpha",
            Self::Rgb555 { alpha: false } => "15-bit colour",
            Self::Rgb555 { alpha: true } => "15-bit colour with 1-bit alpha",
            Self::Bgr => "24-bit colour",
            Self::Bgra { alpha: false } => "32-bit colour",
            Self::Bgra { alpha: true } => "32-bit colour with alpha",
        }
    }
}

/// The low five bits of `v` as eight.
fn widen5(v: u16) -> u8 {
    let v = (v & 31) as u8;
    v << 3 | v >> 2
}

/// The low six bits of `v` as eight.
fn widen6(v: u16) -> u8 {
    let v = (v & 63) as u8;
    v << 2 | v >> 4
}

struct TgaPalette {
    at: usize,
    first: usize,
    entries: usize,
    /// Two-byte indices.
    wide: bool,
}

struct Tga {
    /// How a pixel is stored, or a palette entry when there is a palette.
    pixel: TgaPixel,
    palette: Option<TgaPalette>,
    rle: bool,
    from_top: bool,
    from_right: bool,
    data_at: usize,
}

impl Tga {
    fn stored_bytes(&self) -> usize {
        match &self.palette {
            Some(palette) => 1 + usize::from(palette.wide),
            None => self.pixel.bytes(),
        }
    }
}

/// TGA has no signature at the front, so every field has to be one a writer
/// could have produced.
fn tga_header(head: &[u8]) -> Option<(u32, u32, Tga)> {
    let &[id_len, map_type, image_type] = head.get(..3)? else {
        return None;
    };
    let map_first = usize::from(field::u16le(head, 3)?);
    let map_len = usize::from(field::u16le(head, 5)?);
    let map_bits = *head.get(7)?;
    let width = u32::from(field::u16le(head, 12)?);
    let height = u32::from(field::u16le(head, 14)?);
    let bits = *head.get(16)?;
    let descriptor = *head.get(17)?;
    let alpha_bits = descriptor & 15;
    if width == 0 || height == 0 || map_type > 1 || descriptor & 0xC0 != 0 {
        return None;
    }
    let map_at = 18 + usize::from(id_len);
    let map_bytes = match map_bits {
        _ if map_type == 0 => 0,
        15 | 16 => 2,
        24 => 3,
        32 => 4,
        _ => return None,
    };
    // Without a palette these fields mean nothing, and every writer zeroes them.
    if map_type == 0 && (map_len != 0 || map_first != 0 || !matches!(map_bits, 0 | 24 | 32)) {
        return None;
    }
    let (pixel, palette) = match image_type {
        1 | 9 => {
            if map_type != 1 || map_len == 0 || !matches!(bits, 8 | 16) || alpha_bits > 8 {
                return None;
            }
            // The descriptor's alpha bits describe the palette entries here,
            // and writers disagree about it: a 32-bit entry has an alpha byte.
            let pixel = TgaPixel::new(map_bits, if map_bits == 32 { 8 } else { 0 })?;
            let palette = TgaPalette {
                at: map_at,
                first: map_first,
                entries: map_len,
                wide: bits == 16,
            };
            (pixel, Some(palette))
        }
        2 | 10 => (TgaPixel::new(bits, alpha_bits)?, None),
        3 | 11 => match (bits, alpha_bits) {
            // Some writers count the grey byte itself as eight alpha bits.
            (8, 0 | 8) => (TgaPixel::Grey { alpha: false }, None),
            (16, 8) => (TgaPixel::Grey { alpha: true }, None),
            _ => return None,
        },
        _ => return None,
    };
    let tga = Tga {
        pixel,
        palette,
        rle: image_type >= 9,
        from_top: descriptor & 0x20 != 0,
        from_right: descriptor & 0x10 != 0,
        data_at: map_at + map_len * map_bytes,
    };
    Some((width, height, tga))
}

fn probe_tga(head: &[u8], tail: &[u8], len: u64, ext: &str) -> Option<Probe> {
    let signed = len >= (18 + TAIL_BYTES) as u64 && tail.ends_with(TGA_FOOTER);
    if !signed && !matches!(ext, "tga" | "icb" | "vda" | "vst") {
        return None;
    }
    let mut info = texture("TGA image", "image/x-tga");
    let Some((width, height, tga)) = tga_header(head) else {
        return signed.then(|| Probe {
            info,
            plan: Err("This kind of TGA image cannot be previewed.".into()),
        });
    };
    let pixels = u64::from(width) * u64::from(height);
    let stored = tga.stored_bytes() as u64;
    let least = if tga.rle {
        // A packet covers 128 pixels at most.
        pixels.div_ceil(128) * (1 + stored)
    } else {
        pixels * stored
    };
    let whole = check_length(tga.data_at, least, len);
    if !signed && whole.is_err() {
        return None;
    }
    dimensions(&mut info, width, height, 1);
    let palette = if tga.palette.is_some() {
        "Palette of "
    } else {
        ""
    };
    info.fact("Pixel format", format!("{palette}{}", tga.pixel.name()));
    info.fact("Compression", if tga.rle { "Run-length" } else { "None" });
    let plan = check_size(width, height).and(whole).map(|()| Plan {
        width,
        height,
        layout: Layout::Tga(tga),
    });
    Some(Probe { info, plan })
}

fn decode_tga(bytes: &[u8], tga: &Tga, canvas: &mut Canvas) -> Result<(), String> {
    let palette = match &tga.palette {
        None => Vec::new(),
        Some(palette) => {
            let size = tga.pixel.bytes();
            let raw = Bytes::new(bytes, palette.at)
                .take(palette.entries.saturating_mul(size))
                .ok_or(ENDS_EARLY)?;
            raw.chunks_exact(size)
                .filter_map(|entry| tga.pixel.read(entry))
                .collect()
        }
    };
    let colour = |raw: &[u8]| -> Result<[u8; 4], String> {
        match &tga.palette {
            None => tga.pixel.read(raw).ok_or_else(|| ENDS_EARLY.to_string()),
            Some(map) => {
                let index = match *raw {
                    [low] => usize::from(low),
                    [low, high] => usize::from(u16::from_le_bytes([low, high])),
                    _ => return Err(ENDS_EARLY.into()),
                };
                index
                    .checked_sub(map.first)
                    .and_then(|at| palette.get(at).copied())
                    .ok_or_else(|| "The picture uses a colour its palette does not have.".into())
            }
        }
    };
    let (width, height, total) = (canvas.width, canvas.height, canvas.pixels());
    let mut place = |index: usize, colour: [u8; 4]| {
        let (x, y) = (index % width, index / width);
        let x = if tga.from_right { width - 1 - x } else { x };
        let y = if tga.from_top { y } else { height - 1 - y };
        canvas.put(x, y, colour);
    };
    let stored = tga.stored_bytes();
    let mut data = Bytes::new(bytes, tga.data_at);
    let mut index = 0;
    // Packets may run on from one row into the next, so rows do not matter here.
    while index < total {
        let (repeat, count) = if tga.rle {
            let packet = data.byte().ok_or(ENDS_EARLY)?;
            (packet & 0x80 != 0, usize::from(packet & 0x7F) + 1)
        } else {
            (false, width)
        };
        let end = index.saturating_add(count).min(total);
        if repeat {
            let value = colour(data.take(stored).ok_or(ENDS_EARLY)?)?;
            (index..end).for_each(|at| place(at, value));
        } else {
            for at in index..end {
                place(at, colour(data.take(stored).ok_or(ENDS_EARLY)?)?);
            }
        }
        index = end;
    }
    Ok(())
}

// ---- QOI ----

fn probe_qoi(head: &[u8]) -> Probe {
    let mut info = texture("QOI image", "image/qoi");
    let width = field::u32be(head, 4).unwrap_or(0);
    let height = field::u32be(head, 8).unwrap_or(0);
    let channels = head.get(12).copied().unwrap_or(0);
    if height > 0 {
        dimensions(&mut info, width, height, 1);
    }
    info.fact(
        "Pixel format",
        match channels {
            3 => "RGB, 8 bits per channel",
            4 => "RGBA, 8 bits per channel",
            _ => "",
        },
    );
    info.fact(
        "Colour space",
        match head.get(13) {
            Some(0) => "sRGB with linear alpha",
            Some(1) => "Linear",
            _ => "",
        },
    );
    let plan = if matches!(channels, 3 | 4) {
        check_size(width, height).map(|()| Plan {
            width,
            height,
            layout: Layout::Qoi {
                alpha: channels == 4,
            },
        })
    } else {
        Err("The QOI header is damaged.".into())
    };
    Probe { info, plan }
}

fn decode_qoi(bytes: &[u8], alpha: bool, canvas: &mut Canvas) -> Result<(), String> {
    let mut data = Bytes::new(bytes, 14);
    let mut seen = [[0u8; 4]; 64];
    let mut pixel = [0, 0, 0, 255u8];
    let mut run = 0u8;
    for index in 0..canvas.pixels() {
        if run > 0 {
            run -= 1;
        } else {
            let tag = data.byte().ok_or(ENDS_EARLY)?;
            let [r, g, b, a] = pixel;
            match tag {
                0xFE => {
                    let [r, g, b] = data.array().ok_or(ENDS_EARLY)?;
                    pixel = [r, g, b, a];
                }
                0xFF => pixel = data.array().ok_or(ENDS_EARLY)?,
                0x00..=0x3F => pixel = seen.get(usize::from(tag)).copied().unwrap_or(pixel),
                0x40..=0x7F => {
                    let step = |channel: u8, shift: u8| {
                        channel.wrapping_add(tag >> shift & 3).wrapping_sub(2)
                    };
                    pixel = [step(r, 4), step(g, 2), step(b, 0), a];
                }
                0x80..=0xBF => {
                    let low = data.byte().ok_or(ENDS_EARLY)?;
                    let green = (tag & 63).wrapping_sub(32);
                    let step = |channel: u8, extra: u8| {
                        channel
                            .wrapping_add(green)
                            .wrapping_add(extra)
                            .wrapping_sub(8)
                    };
                    pixel = [
                        step(r, low >> 4),
                        g.wrapping_add(green),
                        step(b, low & 15),
                        a,
                    ];
                }
                // 63 and 64 are the two tags above, so a run is 62 at most.
                _ => run = tag & 63,
            }
            let [r, g, b, a] = pixel.map(usize::from);
            if let Some(slot) = seen.get_mut((r * 3 + g * 5 + b * 7 + a * 11) % 64) {
                *slot = pixel;
            }
        }
        let [r, g, b, a] = pixel;
        canvas.put_nth(index, [r, g, b, if alpha { a } else { 255 }]);
    }
    Ok(())
}

// ---- PNM ----

/// The next whitespace-separated word of a PNM header, comments skipped.
fn pnm_word<'a>(head: &'a [u8], at: &mut usize) -> Option<&'a str> {
    loop {
        match head.get(*at)? {
            b'#' => {
                while !matches!(head.get(*at)?, b'\n' | b'\r') {
                    *at += 1;
                }
            }
            c if c.is_ascii_whitespace() => *at += 1,
            _ => break,
        }
    }
    let start = *at;
    while !head.get(*at)?.is_ascii_whitespace() {
        *at += 1;
    }
    std::str::from_utf8(head.get(start..*at)?).ok()
}

/// The signature is two letters, so a header that does not parse is not PNM.
fn probe_pnm(head: &[u8], len: u64) -> Option<Probe> {
    let magic = head.get(..2)?;
    if !matches!(magic, b"P5" | b"P6" | b"P7") || !head.get(2)?.is_ascii_whitespace() {
        return None;
    }
    let mut at = 2;
    let number = |at: &mut usize| pnm_word(head, at)?.parse::<u32>().ok();
    let (format, mime, width, height, depth, max);
    if magic == b"P7" {
        (format, mime) = ("PAM image", "image/x-portable-arbitrarymap");
        let (mut w, mut h, mut d, mut m) = (None, None, None, None);
        loop {
            match pnm_word(head, &mut at)? {
                "WIDTH" => w = number(&mut at),
                "HEIGHT" => h = number(&mut at),
                "DEPTH" => d = number(&mut at),
                "MAXVAL" => m = number(&mut at),
                "TUPLTYPE" => {
                    while *head.get(at)? != b'\n' {
                        at += 1;
                    }
                }
                "ENDHDR" => break,
                _ => return None,
            }
        }
        (width, height, depth, max) = (w?, h?, d?, m?);
    } else {
        (format, mime, depth) = if magic == b"P5" {
            ("PGM image", "image/x-portable-graymap", 1)
        } else {
            ("PPM image", "image/x-portable-pixmap", 3)
        };
        (width, height, max) = (number(&mut at)?, number(&mut at)?, number(&mut at)?);
    }
    if width == 0 || height == 0 || depth == 0 || !(1..=65_535).contains(&max) {
        return None;
    }
    // Exactly one whitespace byte separates the header from the pixels.
    at += 1;
    let mut info = texture(format, mime);
    dimensions(&mut info, width, height, 1);
    let bits = if max > 255 { 16 } else { 8 };
    info.fact(
        "Pixel format",
        match depth {
            1 => format!("Greyscale, {bits} bits per channel"),
            2 => format!("Greyscale with alpha, {bits} bits per channel"),
            3 => format!("RGB, {bits} bits per channel"),
            4 => format!("RGBA, {bits} bits per channel"),
            n => format!("{n} channels, {bits} bits each"),
        },
    );
    info.fact("Largest value", max.to_string());
    let plan = if max > 255 || depth > 4 {
        Err("Only pictures with 8 bits per channel can be previewed.".into())
    } else {
        check_size(width, height)
            .and_then(|()| {
                let pixels = u64::from(width) * u64::from(height);
                check_length(at, pixels * u64::from(depth), len)
            })
            .map(|()| Plan {
                width,
                height,
                layout: Layout::Pnm {
                    at,
                    depth: depth as usize,
                    max,
                },
            })
    };
    Some(Probe { info, plan })
}

fn decode_pnm(
    bytes: &[u8],
    at: usize,
    depth: usize,
    max: u32,
    canvas: &mut Canvas,
) -> Result<(), String> {
    let needed = canvas.pixels().saturating_mul(depth);
    let raw = Bytes::new(bytes, at).take(needed).ok_or(ENDS_EARLY)?;
    let max = max.max(1);
    let level = |v: u8| ((u32::from(v).min(max) * 255 + max / 2) / max) as u8;
    for (index, pixel) in raw.chunks_exact(depth.max(1)).enumerate() {
        let colour = match *pixel {
            [v] => [level(v), level(v), level(v), 255],
            [v, a] => [level(v), level(v), level(v), level(a)],
            [r, g, b] => [level(r), level(g), level(b), 255],
            [r, g, b, a] => [level(r), level(g), level(b), level(a)],
            _ => return Err(ENDS_EARLY.into()),
        };
        canvas.put_nth(index, colour);
    }
    Ok(())
}

// ---- Radiance HDR ----

fn header_line<'a>(head: &'a [u8], at: &mut usize) -> Option<&'a str> {
    let rest = head.get(*at..)?;
    let end = rest.iter().position(|&b| b == b'\n')?;
    *at += end + 1;
    std::str::from_utf8(rest.get(..end)?).ok()
}

fn probe_hdr(head: &[u8]) -> Option<Probe> {
    if !head.starts_with(b"#?RADIANCE\n") && !head.starts_with(b"#?RGBE\n") {
        return None;
    }
    let mut info = texture("Radiance HDR image", "image/vnd.radiance");
    let mut at = 0;
    let (mut pixels, mut software) = (String::new(), String::new());
    let mut size = None;
    while let Some(line) = header_line(head, &mut at) {
        if line.is_empty() {
            let resolution = header_line(head, &mut at).unwrap_or_default();
            let words: Vec<&str> = resolution.split(' ').collect();
            if let [a, first, b, second] = words[..] {
                size = first
                    .parse::<u32>()
                    .ok()
                    .zip(second.parse::<u32>().ok())
                    .map(|(first, second)| (a, first, b, second));
            }
            break;
        }
        if let Some(value) = line.strip_prefix("FORMAT=") {
            pixels = value.trim().to_string();
        } else if let Some(value) = line.strip_prefix("SOFTWARE=") {
            software = value.to_string();
        }
    }
    let plan = match size {
        Some(("-Y" | "+Y", height, "+X" | "-X", width))
        | Some(("+X" | "-X", width, "-Y" | "+Y", height)) => {
            if height > 0 {
                dimensions(&mut info, width, height, 1);
            }
            if pixels != "32-bit_rle_rgbe" {
                Err("Only RGBE pictures can be previewed.".into())
            } else if !matches!(size, Some(("-Y", _, "+X", _))) {
                Err("Rotated or mirrored HDR pictures cannot be previewed.".into())
            } else {
                check_size(width, height).map(|()| Plan {
                    width,
                    height,
                    layout: Layout::Hdr { at },
                })
            }
        }
        _ => Err("The HDR header is damaged.".into()),
    };
    info.fact(
        "Pixel format",
        match pixels.as_str() {
            "32-bit_rle_rgbe" => "RGB with a shared exponent (RGBE)",
            "32-bit_rle_xyze" => "XYZ with a shared exponent (XYZE)",
            _ => "",
        },
    );
    info.fact("Software", software);
    Some(Probe { info, plan })
}

/// One scanline of RGBE pixels, in any of the three ways Radiance stored them.
fn hdr_scanline(data: &mut Bytes, width: usize, line: &mut Vec<[u8; 4]>) -> Option<()> {
    line.clear();
    line.resize(width, [0; 4]);
    let first = data.array::<4>()?;
    let marker = [2, 2, (width >> 8) as u8, width as u8];
    if (8..0x8000).contains(&width) && first == marker {
        for channel in 0..4 {
            let mut x = 0;
            while x < width {
                let code = data.byte()?;
                let run = code > 128;
                let count = usize::from(if run { code - 128 } else { code });
                if count == 0 || x + count > width {
                    return None;
                }
                let repeated = if run { Some(data.byte()?) } else { None };
                for pixel in line.iter_mut().skip(x).take(count) {
                    let value = match repeated {
                        Some(value) => value,
                        None => data.byte()?,
                    };
                    if let Some(cell) = pixel.get_mut(channel) {
                        *cell = value;
                    }
                }
                x += count;
            }
        }
        return Some(());
    }
    // Flat pixels, where (1, 1, 1, n) repeats the one before. Consecutive
    // repeats give higher digits of the same count.
    let (mut x, mut shift, mut pixel, mut last) = (0usize, 0u32, first, None);
    loop {
        if let [1, 1, 1, digits] = pixel {
            let count = usize::from(digits).checked_shl(shift)?;
            let end = x.checked_add(count)?;
            if end > width {
                return None;
            }
            let value = last?;
            line.get_mut(x..end)?.fill(value);
            x = end;
            shift = if shift < 24 { shift + 8 } else { return None };
        } else {
            *line.get_mut(x)? = pixel;
            last = Some(pixel);
            x += 1;
            shift = 0;
        }
        if x >= width {
            return Some(());
        }
        pixel = data.array()?;
    }
}

fn decode_hdr(bytes: &[u8], at: usize, canvas: &mut Canvas) -> Result<(), String> {
    // A mantissa and an exponent are one byte each, so every displayable level
    // fits in a table and the power function runs once per pair.
    let levels: Vec<u8> = (0..=u16::MAX)
        .map(|key| {
            let [exponent, mantissa] = key.to_be_bytes();
            if exponent == 0 {
                return 0;
            }
            let linear = f64::from(mantissa) * 2f64.powi(i32::from(exponent) - 136);
            (linear.min(1.0).powf(1.0 / 2.2) * 255.0).round() as u8
        })
        .collect();
    let level = |mantissa: u8, exponent: u8| {
        let key = usize::from(exponent) << 8 | usize::from(mantissa);
        levels.get(key).copied().unwrap_or(0)
    };
    let mut data = Bytes::new(bytes, at);
    let mut line = Vec::new();
    for y in 0..canvas.height {
        hdr_scanline(&mut data, canvas.width, &mut line)
            .ok_or("The HDR picture data is damaged or cut short.")?;
        for (x, &[r, g, b, e]) in line.iter().enumerate() {
            canvas.put(x, y, [level(r, e), level(g, e), level(b, e), 255]);
        }
    }
    Ok(())
}

// ---- DDS ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Block {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc7,
}

impl Block {
    pub(super) fn bytes(self) -> usize {
        match self {
            Self::Bc1 | Self::Bc4 => 8,
            _ => 16,
        }
    }
}

#[derive(Clone, Copy)]
struct Masked {
    /// Bytes per pixel.
    size: usize,
    /// Red, green, blue and alpha; zero when the channel is not stored.
    masks: [u32; 4],
    /// Red holds the brightness of all three.
    grey: bool,
}

enum DdsPixels {
    Blocks(Block),
    Masked(Masked),
}

fn masked(size: usize, masks: [u32; 4], grey: bool) -> Option<DdsPixels> {
    let limit = u32::MAX.checked_shr(32 - 8 * size as u32)?;
    let sound = |mask: u32| {
        let low = mask.checked_shr(mask.trailing_zeros()).unwrap_or(0);
        mask & !limit == 0 && low & low.wrapping_add(1) == 0
    };
    (masks.iter().all(|&mask| sound(mask)) && masks.iter().any(|&mask| mask != 0))
        .then_some(DdsPixels::Masked(Masked { size, masks, grey }))
}

/// The DXGI formats found in game textures: a name, and how to decode it.
fn dxgi(format: u32) -> (String, Option<DdsPixels>) {
    let blocks = |block| Some(DdsPixels::Blocks(block));
    let (name, pixels) = match format {
        2 => ("RGBA, 32-bit float", None),
        10 => ("RGBA, 16-bit float", None),
        11 => ("RGBA, 16 bits per channel", None),
        24 => (
            "RGB10 A2",
            masked(4, [0x3FF, 0xF_FC00, 0x3FF0_0000, 0xC000_0000], false),
        ),
        26 => ("R11 G11 B10 float", None),
        27..=29 => (
            "RGBA, 8 bits per channel",
            masked(4, [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000], false),
        ),
        48 | 49 => (
            "RG, 8 bits per channel",
            masked(2, [0xFF, 0xFF00, 0, 0], false),
        ),
        60 | 61 => ("Red, 8 bits", masked(1, [0xFF, 0, 0, 0], true)),
        67 => ("RGB9 E5 float", None),
        70..=72 => ("BC1 (DXT1)", blocks(Block::Bc1)),
        73..=75 => ("BC2 (DXT3)", blocks(Block::Bc2)),
        76..=78 => ("BC3 (DXT5)", blocks(Block::Bc3)),
        79 | 80 => ("BC4", blocks(Block::Bc4)),
        81 => ("BC4, signed", None),
        82 | 83 => ("BC5", blocks(Block::Bc5)),
        84 => ("BC5, signed", None),
        85 => ("B5 G6 R5", masked(2, [0xF800, 0x7E0, 0x1F, 0], false)),
        86 => (
            "B5 G5 R5 A1",
            masked(2, [0x7C00, 0x3E0, 0x1F, 0x8000], false),
        ),
        87 | 90 | 91 => (
            "BGRA, 8 bits per channel",
            masked(4, [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000], false),
        ),
        88 | 92 | 93 => (
            "BGRX, 8 bits per channel",
            masked(4, [0xFF_0000, 0xFF00, 0xFF, 0], false),
        ),
        94 | 95 => ("BC6H", None),
        96 => ("BC6H, signed", None),
        97..=99 => ("BC7", blocks(Block::Bc7)),
        115 => ("B4 G4 R4 A4", masked(2, [0xF00, 0xF0, 0xF, 0xF000], false)),
        n => return (format!("DXGI format {n}"), None),
    };
    let srgb = matches!(format, 29 | 72 | 75 | 78 | 91 | 93 | 99);
    (
        format!("{name}{}", if srgb { ", sRGB" } else { "" }),
        pixels,
    )
}

/// The pixel-format block of a DDS header that has no DX10 extension.
fn legacy_pixels(head: &[u8]) -> Option<(String, Option<DdsPixels>, Alpha)> {
    let flags = field::u32le(head, 80)?;
    let mut alpha = Alpha::Straight;
    if flags & 4 != 0 {
        let code = head.get(84..88)?;
        let blocks = |block| Some(DdsPixels::Blocks(block));
        let (name, pixels) = match code {
            b"DXT1" => ("BC1 (DXT1)", blocks(Block::Bc1)),
            b"DXT2" => {
                alpha = Alpha::Premultiplied;
                ("BC2 (DXT2, premultiplied alpha)", blocks(Block::Bc2))
            }
            b"DXT3" => ("BC2 (DXT3)", blocks(Block::Bc2)),
            b"DXT4" => {
                alpha = Alpha::Premultiplied;
                ("BC3 (DXT4, premultiplied alpha)", blocks(Block::Bc3))
            }
            b"DXT5" => ("BC3 (DXT5)", blocks(Block::Bc3)),
            b"ATI1" | b"BC4U" => ("BC4", blocks(Block::Bc4)),
            b"ATI2" | b"BC5U" => ("BC5", blocks(Block::Bc5)),
            b"BC4S" => ("BC4, signed", None),
            b"BC5S" => ("BC5, signed", None),
            [36, 0, 0, 0] => ("RGBA, 16 bits per channel", None),
            [113, 0, 0, 0] => ("RGBA, 16-bit float", None),
            [116, 0, 0, 0] => ("RGBA, 32-bit float", None),
            other if other.iter().all(u8::is_ascii_graphic) => {
                return Some((String::from_utf8_lossy(other).into(), None, alpha));
            }
            _ => ("", None),
        };
        return Some((name.into(), pixels, alpha));
    }
    let bits = field::u32le(head, 88)?;
    let size = match bits {
        8 | 16 | 24 | 32 => bits as usize / 8,
        _ => return Some((String::new(), None, alpha)),
    };
    let mask = |index: usize| field::u32le(head, 92 + index * 4).unwrap_or(0);
    // The alpha mask only counts when the flags say there is alpha.
    let alpha_mask = if flags & 3 != 0 { mask(3) } else { 0 };
    let (name, masks, grey) = if flags & 0x40 != 0 {
        ("RGB", [mask(0), mask(1), mask(2), alpha_mask], false)
    } else if flags & 0x2_0000 != 0 {
        ("Greyscale", [mask(0), 0, 0, alpha_mask], true)
    } else if flags & 2 != 0 {
        ("Alpha only", [0, 0, 0, mask(3)], false)
    } else {
        return Some((String::new(), None, alpha));
    };
    let with_alpha = if alpha_mask != 0 && name != "Alpha only" {
        " with alpha"
    } else {
        ""
    };
    Some((
        format!("{name}{with_alpha}, {bits} bits per pixel"),
        masked(size, masks, grey),
        alpha,
    ))
}

fn probe_dds(head: &[u8], len: u64) -> Probe {
    let mut info = texture("DDS texture", "image/vnd-ms.dds");
    let damaged = |info| Probe {
        info,
        plan: Err("The DDS header is damaged.".into()),
    };
    if field::u32le(head, 4) != Some(124) || field::u32le(head, 76) != Some(32) {
        return damaged(info);
    }
    let word = |at| field::u32le(head, at);
    let (Some(flags), Some(height), Some(width), Some(depth), Some(mips), Some(caps2)) =
        (word(8), word(12), word(16), word(24), word(28), word(112))
    else {
        return damaged(info);
    };
    let extended = word(80).is_some_and(|f| f & 4 != 0) && head.get(84..88) == Some(b"DX10");
    let mut layers = 0;
    let mut cube = caps2 & 0x200 != 0;
    let (name, pixels, alpha, at) = if extended {
        let (Some(format), Some(misc), Some(array), Some(misc2)) =
            (word(128), word(136), word(140), word(144))
        else {
            return damaged(info);
        };
        layers = array;
        cube |= misc & 4 != 0;
        let (name, pixels) = dxgi(format);
        let alpha = match misc2 & 7 {
            2 => Alpha::Premultiplied,
            3 => Alpha::Opaque,
            _ => Alpha::Straight,
        };
        (name, pixels, alpha, 148)
    } else {
        let Some((name, pixels, alpha)) = legacy_pixels(head) else {
            return damaged(info);
        };
        (name, pixels, alpha, 128)
    };
    dimensions(
        &mut info,
        width,
        height,
        if flags & 0x80_0000 != 0 { depth } else { 1 },
    );
    info.fact("Pixel format", name);
    // Writers leave the count at zero when there is only the picture itself.
    count(&mut info, "Mip levels", mips.max(1), 1);
    if cube {
        let faces = (caps2 >> 10 & 63).count_ones();
        // DX10 cube maps always have all six and may leave the old bits unset.
        info.fact("Faces", if faces == 0 { 6 } else { faces }.to_string());
    }
    count(&mut info, "Layers", layers, 2);
    let plan = check_size(width, height).and_then(|()| {
        let pixels = pixels.ok_or("This DDS pixel format cannot be previewed.")?;
        let (needed, layout) = match pixels {
            DdsPixels::Blocks(block) => (
                u64::from(width.div_ceil(4)) * u64::from(height.div_ceil(4)) * block.bytes() as u64,
                Layout::Blocks { at, block, alpha },
            ),
            DdsPixels::Masked(masked) => (
                u64::from(width) * u64::from(height) * masked.size as u64,
                Layout::Masked { at, masked, alpha },
            ),
        };
        check_length(at, needed, len)?;
        Ok(Plan {
            width,
            height,
            layout,
        })
    });
    Probe { info, plan }
}

fn decode_masked(
    bytes: &[u8],
    at: usize,
    masked: &Masked,
    canvas: &mut Canvas,
) -> Result<(), String> {
    let needed = canvas.pixels().saturating_mul(masked.size);
    let raw = Bytes::new(bytes, at).take(needed).ok_or(ENDS_EARLY)?;
    let channel = |value: u32, mask: u32, absent: u8| {
        if mask == 0 {
            return absent;
        }
        let shift = mask.trailing_zeros();
        let (value, max) = (u64::from((value & mask) >> shift), u64::from(mask >> shift));
        ((value * 255 + max / 2) / max) as u8
    };
    let [red, green, blue, alpha] = masked.masks;
    for (index, pixel) in raw.chunks_exact(masked.size.max(1)).enumerate() {
        let value = pixel
            .iter()
            .rev()
            .fold(0u32, |value, &byte| value << 8 | u32::from(byte));
        let r = channel(value, red, 0);
        let (g, b) = if masked.grey {
            (r, r)
        } else {
            (channel(value, green, 0), channel(value, blue, 0))
        };
        canvas.put_nth(index, [r, g, b, channel(value, alpha, 255)]);
    }
    Ok(())
}

fn decode_blocks(bytes: &[u8], at: usize, block: Block, canvas: &mut Canvas) -> Result<(), String> {
    let mut data = Bytes::new(bytes, at);
    for top in (0..canvas.height).step_by(4) {
        for left in (0..canvas.width).step_by(4) {
            let raw = data.take(block.bytes()).ok_or(ENDS_EARLY)?;
            let texels = block_texels(raw, block).ok_or(ENDS_EARLY)?;
            for (index, colour) in texels.into_iter().enumerate() {
                canvas.put(left + index % 4, top + index / 4, colour);
            }
        }
    }
    Ok(())
}

pub(super) fn block_texels(raw: &[u8], block: Block) -> Option<[[u8; 4]; 16]> {
    let mut texels = [[0, 0, 0, 255u8]; 16];
    match block {
        Block::Bc1 => texels = colour_block(raw, true)?,
        Block::Bc2 => {
            texels = colour_block(raw.get(8..)?, false)?;
            let alpha = field::u64le(raw, 0)?;
            for (index, [_, _, _, a]) in texels.iter_mut().enumerate() {
                *a = (alpha >> (index * 4) & 15) as u8 * 17;
            }
        }
        Block::Bc3 => {
            texels = colour_block(raw.get(8..)?, false)?;
            for ([_, _, _, a], value) in texels.iter_mut().zip(ramp_block(raw)?) {
                *a = value;
            }
        }
        Block::Bc4 => {
            for (texel, value) in texels.iter_mut().zip(ramp_block(raw)?) {
                *texel = [value, value, value, 255];
            }
        }
        Block::Bc5 => {
            let green = ramp_block(raw.get(8..)?)?;
            for ((texel, r), g) in texels.iter_mut().zip(ramp_block(raw)?).zip(green) {
                *texel = [r, g, 0, 255];
            }
        }
        Block::Bc7 => texels = bc7_block(u128::from_le_bytes(raw.try_into().ok()?)),
    }
    Some(texels)
}

/// The two-endpoint colour block shared by BC1, BC2 and BC3. Only BC1 has the
/// variant with a transparent fourth colour.
fn colour_block(raw: &[u8], cutout: bool) -> Option<[[u8; 4]; 16]> {
    let (first, second) = (field::u16le(raw, 0)?, field::u16le(raw, 2)?);
    let bits = field::u32le(raw, 4)?;
    let widen = |v: u16| [widen5(v >> 11), widen6(v >> 5), widen5(v), 255];
    let (a, b) = (widen(first), widen(second));
    let mix = |x: u16, y: u16| {
        let mut out = [255; 4];
        for (cell, (&p, &q)) in out.iter_mut().zip(a.iter().zip(&b)) {
            *cell = ((u16::from(p) * x + u16::from(q) * y) / (x + y)) as u8;
        }
        out
    };
    let palette = if cutout && first <= second {
        [a, b, mix(1, 1), [0; 4]]
    } else {
        [a, b, mix(2, 1), mix(1, 2)]
    };
    let mut texels = [[0; 4]; 16];
    for (index, texel) in texels.iter_mut().enumerate() {
        *texel = *palette.get((bits >> (index * 2) & 3) as usize)?;
    }
    Some(texels)
}

/// The eight-step single-channel block of BC3 alpha, BC4 and BC5.
fn ramp_block(raw: &[u8]) -> Option<[u8; 16]> {
    let bits = field::u64le(raw, 0)?;
    let (a, b) = (bits as u8, (bits >> 8) as u8);
    let mix = |x: u16, y: u16| ((u16::from(a) * x + u16::from(b) * y) / (x + y)) as u8;
    let ramp = if a > b {
        [
            a,
            b,
            mix(6, 1),
            mix(5, 2),
            mix(4, 3),
            mix(3, 4),
            mix(2, 5),
            mix(1, 6),
        ]
    } else {
        [a, b, mix(4, 1), mix(3, 2), mix(2, 3), mix(1, 4), 0, 255]
    };
    let mut values = [0; 16];
    for (index, value) in values.iter_mut().enumerate() {
        *value = *ramp.get((bits >> (16 + index * 3) & 7) as usize)?;
    }
    Some(values)
}

// ---- BC7 ----

/// How one of the eight BC7 modes divides its 128 bits.
struct Bc7Mode {
    subsets: usize,
    partition_bits: u32,
    rotation_bits: u32,
    selector_bits: u32,
    colour_bits: u32,
    alpha_bits: u32,
    /// Low bits per endpoint, and per subset.
    endpoint_low: u32,
    subset_low: u32,
    index_bits: u32,
    second_bits: u32,
}

const fn bc7_mode(m: [u32; 10]) -> Bc7Mode {
    Bc7Mode {
        subsets: m[0] as usize,
        partition_bits: m[1],
        rotation_bits: m[2],
        selector_bits: m[3],
        colour_bits: m[4],
        alpha_bits: m[5],
        endpoint_low: m[6],
        subset_low: m[7],
        index_bits: m[8],
        second_bits: m[9],
    }
}

const BC7_MODES: [Bc7Mode; 8] = [
    bc7_mode([3, 4, 0, 0, 4, 0, 1, 0, 3, 0]),
    bc7_mode([2, 6, 0, 0, 6, 0, 0, 1, 3, 0]),
    bc7_mode([3, 6, 0, 0, 5, 0, 0, 0, 2, 0]),
    bc7_mode([2, 6, 0, 0, 7, 0, 1, 0, 2, 0]),
    bc7_mode([1, 0, 2, 1, 5, 6, 0, 0, 2, 3]),
    bc7_mode([1, 0, 2, 0, 7, 8, 0, 0, 2, 2]),
    bc7_mode([1, 0, 0, 0, 7, 7, 1, 0, 4, 0]),
    bc7_mode([2, 6, 0, 0, 5, 5, 1, 0, 2, 0]),
];

/// One bit per texel: its subset, for the 64 two-subset partitions.
#[rustfmt::skip]
const BC7_TWO: [u16; 64] = [
    0xcccc, 0x8888, 0xeeee, 0xecc8, 0xc880, 0xfeec, 0xfec8, 0xec80,
    0xc800, 0xffec, 0xfe80, 0xe800, 0xffe8, 0xff00, 0xfff0, 0xf000,
    0xf710, 0x008e, 0x7100, 0x08ce, 0x008c, 0x7310, 0x3100, 0x8cce,
    0x088c, 0x3110, 0x6666, 0x366c, 0x17e8, 0x0ff0, 0x718e, 0x399c,
    0xaaaa, 0xf0f0, 0x5a5a, 0x33cc, 0x3c3c, 0x55aa, 0x9696, 0xa55a,
    0x73ce, 0x13c8, 0x324c, 0x3bdc, 0x6996, 0xc33c, 0x9966, 0x0660,
    0x0272, 0x04e4, 0x4e40, 0x2720, 0xc936, 0x936c, 0x39c6, 0x639c,
    0x9336, 0x9cc6, 0x817e, 0xe718, 0xccf0, 0x0fcc, 0x7744, 0xee22,
];

/// Two bits per texel, for the 64 three-subset partitions.
#[rustfmt::skip]
const BC7_THREE: [u32; 64] = [
    0xaa685050, 0x6a5a5040, 0x5a5a4200, 0x5450a0a8, 0xa5a50000, 0xa0a05050, 0x5555a0a0, 0x5a5a5050,
    0xaa550000, 0xaa555500, 0xaaaa5500, 0x90909090, 0x94949494, 0xa4a4a4a4, 0xa9a59450, 0x2a0a4250,
    0xa5945040, 0x0a425054, 0xa5a5a500, 0x55a0a0a0, 0xa8a85454, 0x6a6a4040, 0xa4a45000, 0x1a1a0500,
    0x0050a4a4, 0xaaa59090, 0x14696914, 0x69691400, 0xa08585a0, 0xaa821414, 0x50a4a450, 0x6a5a0200,
    0xa9a58000, 0x5090a0a8, 0xa8a09050, 0x24242424, 0x00aa5500, 0x24924924, 0x24499224, 0x50a50a50,
    0x500aa550, 0xaaaa4444, 0x66660000, 0xa5a0a5a0, 0x50a050a0, 0x69286928, 0x44aaaa44, 0x66666600,
    0xaa444444, 0x54a854a8, 0x95809580, 0x96969600, 0xa85454a8, 0x80959580, 0xaa141414, 0x96960000,
    0xaaaa1414, 0xa05050a0, 0xa0a5a5a0, 0x96000000, 0x40804080, 0xa9a8a9a8, 0xaaaaaa44, 0x2a4a5254,
];

/// The texel of the second subset whose index is stored one bit short.
#[rustfmt::skip]
const BC7_ANCHOR_TWO: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15,
    15, 2, 8, 2, 2, 8, 8, 15, 2, 8, 2, 2, 8, 8, 2, 2,
    15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6,
    6, 2, 6, 8, 15, 15, 2, 2, 15, 15, 15, 15, 15, 2, 2, 15,
];

/// The same for the second and third of three subsets.
#[rustfmt::skip]
const BC7_ANCHOR_THREE: [[u8; 64]; 2] = [
    [
        3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3,
        3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5, 15, 15,
        8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15,
        3, 15, 5, 5, 5, 8, 5, 10, 5, 10, 8, 13, 15, 12, 3, 3,
    ],
    [
        15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8,
        15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6, 10, 15, 15, 10, 8,
        15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8,
        15, 3, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
    ],
];

const BC7_WEIGHTS: [&[u16]; 3] = [
    &[0, 21, 43, 64],
    &[0, 9, 18, 27, 37, 46, 55, 64],
    &[0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64],
];

struct Bits(u128);

impl Bits {
    /// The next `n` bits, `n` at most 8.
    fn take(&mut self, n: u32) -> usize {
        let value = self.0 & ((1 << n) - 1);
        self.0 >>= n;
        value as usize
    }
}

fn bc7_block(raw: u128) -> [[u8; 4]; 16] {
    let number = raw.trailing_zeros();
    // The ninth mode is reserved and decodes to nothing.
    let Some(mode) = BC7_MODES.get(number as usize) else {
        return [[0; 4]; 16];
    };
    let mut bits = Bits(raw >> (number + 1));
    let partition = bits.take(mode.partition_bits);
    let rotation = bits.take(mode.rotation_bits);
    let swap = bits.take(mode.selector_bits) == 1;

    let endpoints = mode.subsets * 2;
    let mut ends = [[0usize; 4]; 6];
    for channel in 0..4 {
        let width = if channel < 3 {
            mode.colour_bits
        } else {
            mode.alpha_bits
        };
        for end in ends.iter_mut().take(endpoints) {
            end[channel] = bits.take(width);
        }
    }
    let shared = mode.endpoint_low + mode.subset_low;
    if shared > 0 {
        let mut low = 0;
        for (index, end) in ends.iter_mut().take(endpoints).enumerate() {
            if mode.endpoint_low == 1 || index % 2 == 0 {
                low = bits.take(1);
            }
            for value in end {
                *value = *value << 1 | low;
            }
        }
    }
    let ends = ends.map(|end| {
        let mut wide = [255u16; 4];
        for (channel, (cell, value)) in wide.iter_mut().zip(end).enumerate() {
            let width = if channel < 3 {
                mode.colour_bits
            } else {
                mode.alpha_bits
            };
            if width > 0 {
                let width = width + shared;
                let high = (value << (8 - width)) as u16;
                *cell = high | high >> width;
            }
        }
        wide
    });

    let subset = |texel: usize| match mode.subsets {
        2 => BC7_TWO.get(partition).map_or(0, |p| p >> texel & 1) as usize,
        3 => BC7_THREE.get(partition).map_or(0, |p| p >> (texel * 2) & 3) as usize,
        _ => 0,
    };
    let anchor = |texel: usize| {
        let is = |table: &[u8; 64]| table.get(partition).map(|&a| usize::from(a)) == Some(texel);
        texel == 0
            || match mode.subsets {
                2 => is(&BC7_ANCHOR_TWO),
                3 => BC7_ANCHOR_THREE.iter().any(is),
                _ => false,
            }
    };
    let mut first = [0; 16];
    for (texel, index) in first.iter_mut().enumerate() {
        *index = bits.take(mode.index_bits - u32::from(anchor(texel)));
    }
    let mut second = first;
    if mode.second_bits > 0 {
        for (texel, index) in second.iter_mut().enumerate() {
            *index = bits.take(mode.second_bits - u32::from(texel == 0));
        }
    }
    let weight = |width: u32, index: usize| {
        BC7_WEIGHTS
            .get(width.saturating_sub(2) as usize)
            .and_then(|table| table.get(index).copied())
            .unwrap_or(0)
    };

    let mut texels = [[0; 4]; 16];
    for (texel, out) in texels.iter_mut().enumerate() {
        let from = subset(texel) * 2;
        let (Some(a), Some(b)) = (ends.get(from), ends.get(from + 1)) else {
            continue;
        };
        let first = weight(mode.index_bits, first[texel]);
        let second = if mode.second_bits > 0 {
            weight(mode.second_bits, second[texel])
        } else {
            first
        };
        let (colour, alpha) = if swap {
            (second, first)
        } else {
            (first, second)
        };
        let mix =
            |channel: usize, w: u16| ((a[channel] * (64 - w) + b[channel] * w + 32) >> 6) as u8;
        *out = [
            mix(0, colour),
            mix(1, colour),
            mix(2, colour),
            mix(3, alpha),
        ];
        if rotation > 0 {
            out.swap(rotation - 1, 3);
        }
    }
    texels
}

// ---- Formats that are named but not decoded ----

fn undecodable(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    const KTX1: &[u8] = b"\xABKTX 11\xBB\r\n\x1A\n";
    const KTX2: &[u8] = b"\xABKTX 20\xBB\r\n\x1A\n";
    if head.starts_with(KTX1) {
        return Some(ktx1(head));
    }
    if head.starts_with(KTX2) {
        return Some(ktx2(head));
    }
    if head.starts_with(b"PVR\x03") || head.starts_with(b"\x03RVP") {
        return Some(pvr3(head));
    }
    if head.starts_with(&[52, 0, 0, 0]) && head.get(44..48) == Some(b"PVR!") {
        return Some(pvr2(head));
    }
    if head.starts_with(b"VTF\0") {
        return Some(vtf(head));
    }
    if head.starts_with(&[0x13, 0xAB, 0xA1, 0x5C]) {
        return Some(astc(head));
    }
    if head.starts_with(&[0x76, 0x2F, 0x31, 0x01]) {
        return Some(exr(src));
    }
    basis(src, head).or_else(|| crn(src, head))
}

fn faces_and_layers(info: &mut AssetInspection, mips: u32, faces: u32, layers: u32) {
    count(info, "Mip levels", mips, 1);
    count(info, "Faces", faces, 2);
    count(info, "Layers", layers, 1);
}

fn ktx1(head: &[u8]) -> AssetInspection {
    let mut info = texture("KTX texture", "image/ktx");
    let word: fn(&[u8], usize) -> Option<u32> = match head.get(12..16) {
        Some([1, 2, 3, 4]) => field::u32le,
        Some([4, 3, 2, 1]) => field::u32be,
        _ => return info,
    };
    let get = |at| word(head, at).unwrap_or(0);
    dimensions(&mut info, get(36), get(40), get(44));
    let format = get(28);
    let name = match format {
        0x1907 => "RGB",
        0x1908 => "RGBA",
        0x8051 => "RGB8",
        0x8058 => "RGBA8",
        0x8C41 => "SRGB8",
        0x8C43 => "SRGB8 alpha 8",
        0x881A => "RGBA16 float",
        0x83F0 | 0x83F1 | 0x8C4C | 0x8C4D => "BC1 (DXT1)",
        0x83F2 | 0x8C4E => "BC2 (DXT3)",
        0x83F3 | 0x8C4F => "BC3 (DXT5)",
        0x8DBB => "BC4",
        0x8DBD => "BC5",
        0x8E8C | 0x8E8D => "BC7",
        0x8D64 => "ETC1 RGB",
        0x9274 | 0x9275 => "ETC2 RGB",
        0x9278 | 0x9279 => "ETC2 RGBA",
        0x8C00 | 0x8C01 => "PVRTC1 RGB",
        0x8C02 | 0x8C03 => "PVRTC1 RGBA",
        0x93B0..=0x93BD | 0x93D0..=0x93DD => "ASTC",
        _ => "",
    };
    if name.is_empty() && format != 0 {
        info.fact("Pixel format", format!("OpenGL format 0x{format:04X}"));
    }
    info.fact("Pixel format", name);
    faces_and_layers(&mut info, get(56), get(52), get(48));
    info
}

fn ktx2(head: &[u8]) -> AssetInspection {
    let mut info = texture("KTX2 texture", "image/ktx2");
    let get = |at| field::u32le(head, at).unwrap_or(0);
    dimensions(&mut info, get(20), get(24), get(28));
    let scheme = get(44);
    let format = match (get(12), scheme) {
        (0, 1) => "Basis Universal ETC1S".into(),
        // Undefined covers UASTC and private formats; the header alone cannot
        // tell which.
        (0, _) => String::new(),
        (37, _) => "RGBA8".into(),
        (43, _) => "RGBA8, sRGB".into(),
        (44, _) => "BGRA8".into(),
        (97, _) => "RGBA16 float".into(),
        (131..=134, _) => "BC1 (DXT1)".into(),
        (135 | 136, _) => "BC2 (DXT3)".into(),
        (137 | 138, _) => "BC3 (DXT5)".into(),
        (139 | 140, _) => "BC4".into(),
        (141 | 142, _) => "BC5".into(),
        (143 | 144, _) => "BC6H".into(),
        (145 | 146, _) => "BC7".into(),
        (147 | 148, _) => "ETC2 RGB".into(),
        (149..=152, _) => "ETC2 RGBA".into(),
        (157..=184, _) => "ASTC".into(),
        (n, _) => format!("Vulkan format {n}"),
    };
    info.fact("Pixel format", format);
    info.fact(
        "Supercompression",
        match scheme {
            1 => "BasisLZ",
            2 => "Zstandard",
            3 => "ZLIB",
            _ => "",
        },
    );
    faces_and_layers(&mut info, get(40), get(36), get(32));
    info
}

fn pvr3(head: &[u8]) -> AssetInspection {
    let mut info = texture("PVR texture", "image/x-pvr");
    let little = head.starts_with(b"PVR");
    let get = |at| {
        if little {
            field::u32le(head, at)
        } else {
            field::u32be(head, at)
        }
        .unwrap_or(0)
    };
    dimensions(&mut info, get(28), get(24), get(32));
    let format = if little {
        field::u64le(head, 8)
    } else {
        field::u64be(head, 8)
    };
    let name = match format {
        Some(0) => "PVRTC 2 bpp RGB".into(),
        Some(1) => "PVRTC 2 bpp RGBA".into(),
        Some(2) => "PVRTC 4 bpp RGB".into(),
        Some(3) => "PVRTC 4 bpp RGBA".into(),
        Some(4) => "PVRTC2 2 bpp".into(),
        Some(5) => "PVRTC2 4 bpp".into(),
        Some(6) => "ETC1".into(),
        Some(7) => "BC1 (DXT1)".into(),
        Some(9) => "BC2 (DXT3)".into(),
        Some(11) => "BC3 (DXT5)".into(),
        Some(12) => "BC4".into(),
        Some(13) => "BC5".into(),
        Some(14) => "BC6H".into(),
        Some(15) => "BC7".into(),
        Some(22) => "ETC2 RGB".into(),
        Some(23) => "ETC2 RGBA".into(),
        Some(24) => "ETC2 RGB with 1-bit alpha".into(),
        Some(27..=40) => "ASTC".into(),
        // Uncompressed: four channel letters, then four bit counts.
        Some(value) if value >> 32 != 0 => {
            let [a, b, c, d, bits @ ..] = value.to_le_bytes();
            let channels: Vec<String> = [a, b, c, d]
                .into_iter()
                .zip(bits)
                .filter(|(letter, bits)| letter.is_ascii_lowercase() && *bits > 0)
                .map(|(letter, bits)| format!("{}{bits}", letter.to_ascii_uppercase() as char))
                .collect();
            channels.join(" ")
        }
        _ => String::new(),
    };
    info.fact("Pixel format", name);
    faces_and_layers(&mut info, get(44), get(40), 0);
    count(&mut info, "Layers", get(36), 2);
    info
}

fn pvr2(head: &[u8]) -> AssetInspection {
    let mut info = texture("PVR texture (version 2)", "image/x-pvr");
    let get = |at| field::u32le(head, at).unwrap_or(0);
    dimensions(&mut info, get(8), get(4), 1);
    let flags = get(16);
    info.fact(
        "Pixel format",
        match flags & 0xFF {
            0x10 => "RGBA4444",
            0x11 => "RGBA5551",
            0x12 => "RGBA8888",
            0x13 => "RGB565",
            0x15 => "RGB888",
            0x18 => "PVRTC 2 bpp",
            0x19 => "PVRTC 4 bpp",
            0x1A => "BGRA8888",
            0x36 => "ETC1",
            _ => "",
        },
    );
    // Version 2 counts the levels below the top one.
    count(&mut info, "Mip levels", get(12).saturating_add(1), 1);
    if flags & 0x1000 != 0 {
        info.fact("Faces", "6");
    }
    info
}

fn vtf(head: &[u8]) -> AssetInspection {
    const FORMATS: [&str; 27] = [
        "RGBA8888",
        "ABGR8888",
        "RGB888",
        "BGR888",
        "RGB565",
        "I8",
        "IA88",
        "P8",
        "A8",
        "RGB888 bluescreen",
        "BGR888 bluescreen",
        "ARGB8888",
        "BGRA8888",
        "BC1 (DXT1)",
        "BC2 (DXT3)",
        "BC3 (DXT5)",
        "BGRX8888",
        "BGR565",
        "BGRX5551",
        "BGRA4444",
        "BC1 (DXT1) with 1-bit alpha",
        "BGRA5551",
        "UV88",
        "UVWQ8888",
        "RGBA16 float",
        "RGBA16",
        "UVLX8888",
    ];
    let mut info = texture("Valve texture", "image/vnd.valve.source.texture");
    let (Some(major), Some(minor)) = (field::u32le(head, 4), field::u32le(head, 8)) else {
        return info;
    };
    let short = |at| u32::from(field::u16le(head, at).unwrap_or(0));
    // Depth joined the header in 7.2.
    let depth = if minor >= 2 { short(63) } else { 1 };
    dimensions(&mut info, short(16), short(18), depth);
    let format = field::u32le(head, 52).and_then(|f| FORMATS.get(usize::try_from(f).ok()?));
    info.fact("Pixel format", format.copied().unwrap_or(""));
    count(
        &mut info,
        "Mip levels",
        head.get(56).copied().unwrap_or(0).into(),
        1,
    );
    count(&mut info, "Frames", short(24), 2);
    if field::u32le(head, 20).is_some_and(|flags| flags & 0x4000 != 0) {
        info.fact("Environment map", "Yes");
    }
    info.fact("Version", format!("{major}.{minor}"));
    info
}

fn u24le(head: &[u8], at: usize) -> Option<u32> {
    match *head.get(at..at.checked_add(3)?)? {
        [a, b, c] => Some(u32::from_le_bytes([a, b, c, 0])),
        _ => None,
    }
}

fn astc(head: &[u8]) -> AssetInspection {
    let mut info = texture("ASTC texture", "image/astc");
    if let (Some(w), Some(h), Some(d)) = (u24le(head, 7), u24le(head, 10), u24le(head, 13)) {
        dimensions(&mut info, w, h, d);
    }
    if let Some(&[x @ 3..=12, y @ 3..=12, z @ 1..=6]) = head.get(4..7) {
        let depth = if z > 1 {
            format!(" × {z}")
        } else {
            String::new()
        };
        info.fact("Block size", format!("{x} × {y}{depth}"));
    }
    info
}

/// The signature is two letters, so the fixed header size, the version and the
/// file length have to agree as well.
fn basis(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let version = field::u16le(head, 2)?;
    if !head.starts_with(b"sB")
        || !(0x10..=0x20).contains(&version)
        || field::u16le(head, 4) != Some(77)
        || u64::from(field::u32le(head, 8)?).checked_add(77)? != src.len()
    {
        return None;
    }
    let mut info = texture("Basis Universal texture", "image/x-basis");
    let slices = u64::from(field::u32le(head, 65)?);
    if let Some(slice) = src.read_at(slices, 23) {
        let side = |at| u32::from(field::u16le(&slice, at).unwrap_or(0));
        if side(7) > 0 {
            dimensions(&mut info, side(5), side(7), 1);
        }
    }
    info.fact(
        "Pixel format",
        match head.get(20) {
            Some(0) => "ETC1S",
            Some(1) => "UASTC",
            _ => "",
        },
    );
    let kind = head.get(23).copied().unwrap_or(0);
    info.fact(
        "Texture type",
        match kind {
            0 => "2D",
            1 => "2D array",
            2 => "Cube map array",
            3 => "Video frames",
            4 => "Volume",
            _ => "",
        },
    );
    count(&mut info, "Images", u24le(head, 17).unwrap_or(0), 1);
    Some(info)
}

/// Another two-letter signature; the header repeats the length of the file.
fn crn(src: &Source, head: &[u8]) -> Option<AssetInspection> {
    let header = u64::from(field::u16be(head, 2)?);
    let (width, height) = (field::u16be(head, 12)?, field::u16be(head, 14)?);
    let &[levels, faces, format] = head.get(16..19)? else {
        return None;
    };
    if !head.starts_with(b"Hx")
        || u64::from(field::u32be(head, 6)?) != src.len()
        || !(62..=src.len()).contains(&header)
        || width == 0
        || height == 0
        || !(1..=16).contains(&levels)
        || !matches!(faces, 1 | 6)
    {
        return None;
    }
    let mut info = texture("Crunch texture", "image/x-crn");
    dimensions(&mut info, width.into(), height.into(), 1);
    info.fact(
        "Pixel format",
        match format {
            0 => "BC1 (DXT1)",
            1 => "BC2 (DXT3)",
            2..=6 => "BC3 (DXT5)",
            7 | 8 => "BC5",
            9 => "BC4",
            10 => "ETC1",
            _ => "",
        },
    );
    faces_and_layers(&mut info, levels.into(), faces.into(), 0);
    Some(info)
}

/// The next NUL-terminated name, at most 255 bytes as the format requires.
fn exr_name<'a>(header: &'a [u8], at: &mut usize) -> Option<&'a str> {
    let rest = header.get(*at..)?;
    let end = rest.iter().take(256).position(|&b| b == 0)?;
    *at += end + 1;
    std::str::from_utf8(rest.get(..end)?).ok()
}

fn exr(src: &mut Source) -> AssetInspection {
    let mut info = texture("OpenEXR image", "image/x-exr");
    // Many-layered renders have long channel lists, and those come first.
    let header = src.read_up_to(0, 256 * 1024);
    let Some(flags) = field::u32le(&header, 4) else {
        return info;
    };
    let (mut channels, mut compression, mut size) = (None, "", None);
    let mut at = 8;
    while let Some(name) = exr_name(&header, &mut at).filter(|name| !name.is_empty()) {
        let Some(_kind) = exr_name(&header, &mut at) else {
            break;
        };
        let Some(end) = field::u32le(&header, at)
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| at.checked_add(4)?.checked_add(n))
        else {
            break;
        };
        let Some(value) = header.get(at + 4..end) else {
            break;
        };
        match name {
            "channels" => channels = exr_channels(value),
            "compression" => {
                compression = match value.first() {
                    Some(0) => "None",
                    Some(1) => "RLE",
                    Some(2) => "ZIPS",
                    Some(3) => "ZIP",
                    Some(4) => "PIZ",
                    Some(5) => "PXR24",
                    Some(6) => "B44",
                    Some(7) => "B44A",
                    Some(8) => "DWAA",
                    Some(9) => "DWAB",
                    _ => "",
                }
            }
            "dataWindow" => size = exr_size(value),
            _ => {}
        }
        at = end;
    }
    if let Some((width, height)) = size {
        dimensions(&mut info, width, height, 1);
    }
    info.fact("Pixel format", channels.unwrap_or_default());
    info.fact("Compression", compression);
    let layout = [
        (0x200, "Tiled"),
        (0x800, "Deep data"),
        (0x1000, "Multiple parts"),
    ];
    let layout: Vec<&str> = layout
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    info.fact("Layout", layout.join(", "));
    info
}

/// An inclusive box of two corners.
fn exr_size(value: &[u8]) -> Option<(u32, u32)> {
    let corner = |at| field::u32le(value, at).map(|v| i64::from(v as i32));
    let side = |low: i64, high: i64| u32::try_from(high - low + 1).ok().filter(|&n| n > 0);
    Some((
        side(corner(0)?, corner(8)?)?,
        side(corner(4)?, corner(12)?)?,
    ))
}

/// `A, B, G, R (16-bit float)`, or the count when there are many.
fn exr_channels(value: &[u8]) -> Option<String> {
    let (mut names, mut kinds) = (Vec::new(), Vec::new());
    let mut at = 0;
    loop {
        let name = exr_name(value, &mut at)?;
        if name.is_empty() {
            break;
        }
        let kind = match field::u32le(value, at)? {
            0 => "32-bit integer",
            1 => "16-bit float",
            2 => "32-bit float",
            _ => return None,
        };
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
        names.push(name);
        at = at.checked_add(16)?;
    }
    let listed = match names.len() {
        0 => return None,
        1..=8 => names.join(", "),
        n => format!("{n} channels"),
    };
    Some(format!("{listed} ({})", kinds.join(" and ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn look(bytes: &[u8], ext: &str) -> Option<AssetInspection> {
        let mut file = Cursor::new(bytes);
        inspect(&mut Source::new(&mut file).unwrap(), ext)
    }

    fn facts(info: &AssetInspection) -> Vec<(&str, &str)> {
        let pairs = info.facts.iter();
        pairs
            .map(|fact| (fact.label.as_str(), fact.value.as_str()))
            .collect()
    }

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    fn pixels(bytes: &[u8], ext: &str) -> Vec<[u8; 4]> {
        let picture = decode(bytes, ext).unwrap();
        let size = (picture.width * picture.height * 4) as usize;
        assert_eq!(picture.rgba.len(), size);
        picture.rgba.as_chunks::<4>().0.to_vec()
    }

    /// Eight zero bytes stand for the origin and map fields nobody sets here.
    fn tga(kind: u8, size: (u16, u16), bits: u8, descriptor: u8, data: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 18];
        out[2] = kind;
        put(&mut out, 12, &size.0.to_le_bytes());
        put(&mut out, 14, &size.1.to_le_bytes());
        out[16] = bits;
        out[17] = descriptor;
        out.extend_from_slice(data);
        out
    }

    fn dds(code: &[u8; 4], size: (u32, u32), data: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 128];
        put(&mut out, 0, b"DDS ");
        for (at, value) in [(4, 124), (12, size.1), (16, size.0), (76, 32), (80, 4)] {
            put(&mut out, at, &u32::to_le_bytes(value));
        }
        put(&mut out, 84, code);
        out.extend_from_slice(data);
        out
    }

    fn dx10(format: u32, size: (u32, u32), data: &[u8]) -> Vec<u8> {
        let mut extended = Vec::new();
        for value in [format, 3, 0, 1, 0] {
            extended.extend_from_slice(&u32::to_le_bytes(value));
        }
        extended.extend_from_slice(data);
        dds(b"DX10", size, &extended)
    }

    fn masked_dds(
        flags: u32,
        bits: u32,
        masks: [u32; 4],
        size: (u32, u32),
        data: &[u8],
    ) -> Vec<u8> {
        let mut out = dds(&[0; 4], size, data);
        put(&mut out, 80, &flags.to_le_bytes());
        put(&mut out, 88, &bits.to_le_bytes());
        for (index, mask) in masks.iter().enumerate() {
            put(&mut out, 92 + index * 4, &mask.to_le_bytes());
        }
        out
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const WHITE: [u8; 4] = [255; 4];

    #[test]
    fn tga_origins() {
        // Stored order: red, green, blue, white in a 2 × 2 picture.
        let data = [0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255];
        for (descriptor, expected) in [
            (0x00, [BLUE, WHITE, RED, GREEN]),
            (0x10, [WHITE, BLUE, GREEN, RED]),
            (0x20, [RED, GREEN, BLUE, WHITE]),
            (0x30, [GREEN, RED, WHITE, BLUE]),
        ] {
            let file = tga(2, (2, 2), 24, descriptor, &data);
            assert_eq!(pixels(&file, "tga"), expected);
            let info = look(&file, "tga").unwrap();
            assert_eq!(info.preview, AssetPreview::Texture);
            assert_eq!(
                facts(&info),
                [
                    ("Dimensions", "2 × 2"),
                    ("Pixel format", "24-bit colour"),
                    ("Compression", "None"),
                ]
            );
        }
    }

    #[test]
    fn tga_alpha_counts_only_when_the_header_says_so() {
        let data = [1, 2, 3, 4];
        assert_eq!(
            pixels(&tga(2, (1, 1), 32, 0x28, &data), "tga"),
            [[3, 2, 1, 4]]
        );
        assert_eq!(
            pixels(&tga(2, (1, 1), 32, 0x20, &data), "tga"),
            [[3, 2, 1, 255]]
        );
        // 0b0_11111_00000_00001 without and with the alpha bit in use.
        let data = [0x01, 0x7C];
        assert_eq!(
            pixels(&tga(2, (1, 1), 16, 0x20, &data), "tga"),
            [[255, 0, 8, 255]]
        );
        assert_eq!(
            pixels(&tga(2, (1, 1), 16, 0x21, &data), "tga"),
            [[255, 0, 8, 0]]
        );
        assert_eq!(
            pixels(&tga(2, (1, 1), 15, 0x20, &data), "tga"),
            [[255, 0, 8, 255]]
        );
        assert_eq!(
            pixels(&tga(3, (1, 1), 16, 0x28, &[9, 7]), "tga"),
            [[9, 9, 9, 7]]
        );
        assert_eq!(
            pixels(&tga(3, (1, 1), 8, 0x20, &[9]), "tga"),
            [[9, 9, 9, 255]]
        );
    }

    #[test]
    fn tga_packets_run_across_rows() {
        // Three rows of three: a run of five, then four literal pixels.
        let data = [0x84, 7, 0x03, 1, 2, 3, 4];
        let file = tga(11, (3, 3), 8, 0x20, &data);
        let grey: Vec<u8> = pixels(&file, "tga").iter().map(|pixel| pixel[0]).collect();
        assert_eq!(grey, [7, 7, 7, 7, 7, 1, 2, 3, 4]);
        assert_eq!(
            facts(&look(&file, "tga").unwrap())[2],
            ("Compression", "Run-length")
        );
        assert_eq!(
            decode(&file[..file.len() - 1], "tga").unwrap_err(),
            ENDS_EARLY
        );
    }

    #[test]
    fn tga_palettes() {
        // Two entries, the first of which is index 5.
        let mut data = vec![0, 0, 255, 0, 255, 0];
        data.extend_from_slice(&[6, 5]);
        let mut file = tga(1, (2, 1), 8, 0x20, &data);
        file[1] = 1;
        file[3] = 5;
        file[5] = 2;
        file[7] = 24;
        assert_eq!(pixels(&file, "tga"), [GREEN, RED]);
        assert_eq!(
            facts(&look(&file, "tga").unwrap())[1],
            ("Pixel format", "Palette of 24-bit colour")
        );
        *file.last_mut().unwrap() = 4;
        assert!(decode(&file, "tga").unwrap_err().contains("palette"));
    }

    #[test]
    fn tga_is_not_claimed_loosely() {
        let file = tga(2, (2, 1), 24, 0, &[0; 6]);
        assert!(look(&file, "bin").is_none(), "no footer and no extension");
        assert!(look(&file[..23], "tga").is_none(), "too short");
        let mut signed = file.clone();
        signed.extend_from_slice(&[0; 8]);
        signed.extend_from_slice(TGA_FOOTER);
        assert_eq!(look(&signed, "bin").unwrap().preview, AssetPreview::Texture);
        assert!(decode(&signed, "").is_ok());
        for (at, value) in [(1, 2), (2, 4), (12, 0), (16, 12), (17, 0xC0), (17, 3)] {
            let mut bad = file.clone();
            bad[at] = value;
            assert!(look(&bad, "tga").is_none(), "byte {at} = {value}");
        }
    }

    #[test]
    fn qoi_operations() {
        let mut file = b"qoif\0\0\0\x07\0\0\0\x01\x04\0".to_vec();
        file.extend_from_slice(&[
            0xFE,
            10,
            20,
            30,                     // RGB
            0x40 | 3 << 4 | 1 << 2, // +1, -1, -2
            0x80 | 34,
            8 << 4 | 8, // green +2, others the same
            0xC1,       // a run of two
            0xFF,
            1,
            2,
            3,
            4, // RGBA
            0, // the first again, by its slot below
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            1,
        ]);
        let index = (10 * 3 + 20 * 5 + 30 * 7 + 255 * 11) % 64;
        let at = file.len() - 9;
        file[at] = index as u8;
        let expected = [
            [10, 20, 30, 255],
            [11, 19, 28, 255],
            [13, 21, 30, 255],
            [13, 21, 30, 255],
            [13, 21, 30, 255],
            [1, 2, 3, 4],
            [10, 20, 30, 255],
        ];
        assert_eq!(pixels(&file, ""), expected);
        let info = look(&file, "").unwrap();
        assert_eq!(info.preview, AssetPreview::Texture);
        assert_eq!(
            facts(&info),
            [
                ("Dimensions", "7 × 1"),
                ("Pixel format", "RGBA, 8 bits per channel"),
                ("Colour space", "sRGB with linear alpha"),
            ]
        );
        file[12] = 3;
        assert_eq!(pixels(&file, "")[5], [1, 2, 3, 255]);
    }

    #[test]
    fn pnm_pictures() {
        let grey = b"P5\n# made by hand\n2 1\n100\n\x00\x32";
        assert_eq!(pixels(grey, ""), [[0, 0, 0, 255], [128, 128, 128, 255]]);
        let colour = b"P6 1 1 255 \x01\x00\x03";
        assert_eq!(pixels(colour, ""), [[1, 0, 3, 255]]);
        let alpha = b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n\x01\x00\x03\x04";
        assert_eq!(pixels(alpha, ""), [[1, 0, 3, 4]]);
        let info = look(alpha, "").unwrap();
        assert_eq!(info.format, "PAM image");
        assert_eq!(
            facts(&info),
            [
                ("Dimensions", "1 × 1"),
                ("Pixel format", "RGBA, 8 bits per channel"),
                ("Largest value", "255"),
            ]
        );
        let deep = b"P5 1 1 65535 \0\0";
        assert_eq!(look(deep, "").unwrap().preview, AssetPreview::None);
        assert!(decode(deep, "").is_err());
        assert!(look(b"P5\0\0\0\0\0\0\0\0", "pgm").is_none());
        assert!(look(b"P6 one two 255 \0\0\0", "ppm").is_none());
    }

    #[test]
    fn hdr_scanlines() {
        let head = |width: u32| {
            format!("#?RADIANCE\nSOFTWARE=hand\nFORMAT=32-bit_rle_rgbe\n\n-Y 2 +X {width}\n")
        };
        // 2 × 2 is too narrow for the modern encoding: one flat row, then one
        // with an old-style repeat.
        let mut flat = head(2).into_bytes();
        flat.extend_from_slice(&[128, 64, 0, 129, 128, 128, 128, 136]);
        flat.extend_from_slice(&[128, 64, 0, 129, 1, 1, 1, 1]);
        let mid = 186; // 0.5 to the power 1/2.2
        let first = [255, mid, 0, 255];
        assert_eq!(pixels(&flat, ""), [first, WHITE, first, first]);

        let mut packed = head(8).into_bytes();
        for _ in 0..2 {
            packed.extend_from_slice(&[2, 2, 0, 8]);
            packed.extend_from_slice(&[136, 128]); // red: a run of eight
            packed.extend_from_slice(&[4, 64, 64, 64, 64, 132, 0]); // green
            packed.extend_from_slice(&[136, 0, 136, 129]);
        }
        let row = pixels(&packed, "");
        assert_eq!((row[3], row[4]), (first, RED));
        let info = look(&packed, "").unwrap();
        assert_eq!(info.preview, AssetPreview::Texture);
        assert_eq!(
            facts(&info),
            [
                ("Dimensions", "8 × 2"),
                ("Pixel format", "RGB with a shared exponent (RGBE)"),
                ("Software", "hand"),
            ]
        );
        assert!(decode(&packed[..packed.len() - 1], "").is_err());
        let turned = head(2).replace("-Y", "+Y");
        assert_eq!(
            look(turned.as_bytes(), "").unwrap().preview,
            AssetPreview::None
        );
    }

    /// Left column red, the rest from the block's second colour, and the
    /// variant with a transparent index.
    #[test]
    fn dds_colour_blocks_and_edges() {
        let red = [0x00, 0xF8];
        let blue = [0x1F, 0x00];
        let block = |a: [u8; 2], b: [u8; 2], row: u8| [a[0], a[1], b[0], b[1], row, row, row, row];
        // Indices 0, 1, 2, 3 along each row; red is the larger, so four colours.
        let four = block(red, blue, 0b11_10_01_00);
        let mut data = four.to_vec();
        data.extend_from_slice(&block(blue, red, 0b11_10_01_00));
        let file = dds(b"DXT1", (7, 3), &data);
        let row = pixels(&file, "");
        assert_eq!(row.len(), 21);
        let expected = [
            RED,
            BLUE,
            [170, 0, 85, 255],
            [85, 0, 170, 255],
            BLUE,
            RED,
            [127, 0, 127, 255],
        ];
        assert_eq!(row[..7], expected);
        assert_eq!(row[14..], expected);
        let last = pixels(&dds(b"DXT1", (8, 1), &data), "")[7];
        assert_eq!(last, [0; 4], "the cut-out colour");
        assert_eq!(decode(&file[..file.len() - 1], "").unwrap_err(), ENDS_EARLY);

        let info = look(&file, "").unwrap();
        assert_eq!(
            facts(&info),
            [
                ("Dimensions", "7 × 3"),
                ("Pixel format", "BC1 (DXT1)"),
                ("Mip levels", "1"),
            ]
        );
    }

    #[test]
    fn dds_masks_and_alpha() {
        let masks = [0xF800, 0x7E0, 0x1F, 0];
        let file = masked_dds(0x40, 16, masks, (2, 1), &[0, 0xF8, 0xE0, 0x07]);
        assert_eq!(pixels(&file, ""), [RED, GREEN]);
        let masks = [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000];
        let file = masked_dds(0x41, 32, masks, (1, 1), &[3, 2, 1, 9]);
        assert_eq!(pixels(&file, ""), [[1, 2, 3, 9]]);
        // Without the alpha flag the fourth byte is padding.
        let file = masked_dds(0x40, 32, masks, (1, 1), &[3, 2, 1, 9]);
        assert_eq!(pixels(&file, ""), [[1, 2, 3, 255]]);
        let file = masked_dds(0x2_0000, 8, [0xFF, 0, 0, 0], (1, 1), &[77]);
        assert_eq!(pixels(&file, ""), [[77, 77, 77, 255]]);
        assert_eq!(pixels(&dx10(28, (1, 1), &[1, 2, 3, 4]), ""), [[1, 2, 3, 4]]);
        // A mask outside the pixel cannot be honoured.
        let file = masked_dds(0x2_0000, 8, [0xFF00, 0, 0, 0], (1, 1), &[77]);
        assert_eq!(look(&file, "").unwrap().preview, AssetPreview::None);

        // DXT2 holds colours already multiplied by alpha: 0x8 of 15 is 136.
        let mut data = vec![0x88; 8];
        data.extend_from_slice(&[0, 0x40, 0, 0x40, 0, 0, 0, 0]);
        assert_eq!(pixels(&dds(b"DXT3", (1, 1), &data), ""), [[66, 0, 0, 136]]);
        assert_eq!(pixels(&dds(b"DXT2", (1, 1), &data), ""), [[124, 0, 0, 136]]);
    }

    #[test]
    fn dds_facts_of_cubes_and_arrays() {
        let mut file = dx10(98, (4, 4), &[0; 16]);
        put(&mut file, 28, &3u32.to_le_bytes());
        put(&mut file, 136, &4u32.to_le_bytes());
        put(&mut file, 140, &2u32.to_le_bytes());
        assert_eq!(
            facts(&look(&file, "").unwrap()),
            [
                ("Dimensions", "4 × 4"),
                ("Pixel format", "BC7"),
                ("Mip levels", "3"),
                ("Faces", "6"),
                ("Layers", "2"),
            ]
        );
        let float = dx10(95, (4, 4), &[0; 16]);
        let info = look(&float, "").unwrap();
        assert_eq!(facts(&info)[1], ("Pixel format", "BC6H"));
        assert_eq!(info.preview, AssetPreview::None);
        assert!(decode(&float, "").is_err());
    }

    /// 512 blocks from a fixed generator, checked against the CRC-32 of what
    /// Pillow 13 decodes them to. The BC7 set holds all eight modes with every
    /// partition; the size leaves two texels of the edge blocks unused.
    #[test]
    fn block_formats_match_a_reference_decoder() {
        for (code, words, expected) in [
            (b"DXT1", 1, 0xfcad_4bb8u32),
            (b"DXT3", 2, 0x1a1c_86d5),
            (b"DXT5", 2, 0xfcc7_b057),
            (b"ATI1", 1, 0x6434_c68e),
            (b"ATI2", 2, 0xd1a7_3638),
            (b"DX10", 2, 0x224a_705e),
        ] {
            let mut state = 0x9E37_79B9_7F4A_7C15u64;
            let mut data = Vec::new();
            for index in 0..512u128 {
                let mut block = 0u128;
                for word in 0..words {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    block |= u128::from(state) << (64 * word);
                }
                if code == b"DX10" {
                    let mode = index % 8;
                    block &= !((1 << (mode + 7)) - 1);
                    block |= 1 << mode | (index / 8) << (mode + 1);
                }
                data.extend_from_slice(&block.to_le_bytes()[..words * 8]);
            }
            let file = if code == b"DX10" {
                dx10(98, (126, 62), &data)
            } else {
                dds(code, (126, 62), &data)
            };
            let mut crc = flate2::Crc::new();
            crc.update(&decode(&file, "").unwrap().rgba);
            assert_eq!(crc.sum(), expected, "{}", String::from_utf8_lossy(code));
        }
    }

    #[test]
    fn reserved_bc7_mode_is_blank() {
        assert_eq!(bc7_block(0), [[0; 4]; 16]);
    }

    #[test]
    fn size_is_refused_before_allocating() {
        for size in [(8193, 1), (1, 60_000), (8192, 2049), (0, 4)] {
            let file = dds(b"DXT1", size, &[0; 64]);
            assert!(decode(&file, "").is_err());
            assert_eq!(look(&file, "").unwrap().preview, AssetPreview::None);
        }
        let mut huge = b"qoif".to_vec();
        huge.extend_from_slice(&[0xFF; 8]);
        huge.extend_from_slice(&[4, 0]);
        assert!(decode(&huge, "").unwrap_err().contains("too large"));
        assert_eq!(check_size(8192, 2048), Ok(()));
    }

    fn words(length: usize, fields: &[(usize, u32)]) -> Vec<u8> {
        let mut out = vec![0; length];
        for &(at, value) in fields {
            put(&mut out, at, &value.to_le_bytes());
        }
        out
    }

    /// A file, its format, and its facts.
    type Named = (Vec<u8>, &'static str, Vec<(&'static str, &'static str)>);

    fn named_only() -> Vec<Named> {
        let mut ktx = words(
            64,
            &[
                (12, 0x0403_0201),
                (28, 0x9278),
                (36, 64),
                (40, 32),
                (52, 6),
                (56, 7),
            ],
        );
        put(&mut ktx, 0, b"\xABKTX 11\xBB\r\n\x1A\n");
        let mut ktx2 = words(
            80,
            &[
                (12, 146),
                (20, 64),
                (24, 32),
                (32, 3),
                (36, 1),
                (40, 7),
                (44, 2),
            ],
        );
        put(&mut ktx2, 0, b"\xABKTX 20\xBB\r\n\x1A\n");
        let mut pvr = words(
            52,
            &[(24, 32), (28, 64), (32, 1), (36, 1), (40, 1), (44, 5)],
        );
        put(&mut pvr, 0, b"PVR\x03");
        put(&mut pvr, 8, b"rgba\x08\x08\x08\x08");
        let mut old = words(52, &[(0, 52), (4, 32), (8, 64), (12, 4), (16, 0x19)]);
        put(&mut old, 44, b"PVR!");
        let mut vtf = words(80, &[(4, 7), (8, 2), (12, 80), (52, 15), (24, 4)]);
        put(&mut vtf, 0, b"VTF\0");
        put(&mut vtf, 16, &[0, 2, 0, 1]);
        vtf[56] = 10;
        vtf[63] = 1;
        let astc = b"\x13\xAB\xA1\x5C\x06\x05\x01\x00\x01\0\x40\0\0\x01\0\0".to_vec();
        let mut basis = words(77 + 23, &[(8, 23), (65, 77)]);
        put(&mut basis, 0, b"sB\x13\0\x4D\0");
        basis[17] = 1;
        basis[20] = 1;
        put(&mut basis, 77 + 5, &[64, 0, 32, 0]);
        let mut crn = vec![0; 100];
        put(&mut crn, 0, b"Hx\0\x4E");
        put(&mut crn, 6, &[0, 0, 0, 100, 0, 0, 0, 64, 0, 32, 7, 6, 2]);
        let mut exr = b"\x76\x2F\x31\x01\x02\x02\0\0".to_vec();
        let mut attribute = |name: &str, kind: &str, value: &[u8]| {
            exr.extend_from_slice(format!("{name}\0{kind}\0").as_bytes());
            exr.extend_from_slice(&(value.len() as u32).to_le_bytes());
            exr.extend_from_slice(value);
        };
        let mut channels = Vec::new();
        for name in ["B", "G", "R"] {
            channels.extend_from_slice(name.as_bytes());
            channels.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
        }
        channels.push(0);
        attribute("channels", "chlist", &channels);
        attribute("compression", "compression", &[4]);
        let window = [(-2i32), -1, 61, 30].map(i32::to_le_bytes).concat();
        attribute("dataWindow", "box2i", &window);
        exr.push(0);
        vec![
            (
                ktx,
                "KTX texture",
                vec![
                    ("Dimensions", "64 × 32"),
                    ("Pixel format", "ETC2 RGBA"),
                    ("Mip levels", "7"),
                    ("Faces", "6"),
                ],
            ),
            (
                ktx2,
                "KTX2 texture",
                vec![
                    ("Dimensions", "64 × 32"),
                    ("Pixel format", "BC7"),
                    ("Supercompression", "Zstandard"),
                    ("Mip levels", "7"),
                    ("Layers", "3"),
                ],
            ),
            (
                pvr,
                "PVR texture",
                vec![
                    ("Dimensions", "64 × 32"),
                    ("Pixel format", "R8 G8 B8 A8"),
                    ("Mip levels", "5"),
                ],
            ),
            (
                old,
                "PVR texture (version 2)",
                vec![
                    ("Dimensions", "64 × 32"),
                    ("Pixel format", "PVRTC 4 bpp"),
                    ("Mip levels", "5"),
                ],
            ),
            (
                vtf,
                "Valve texture",
                vec![
                    ("Dimensions", "512 × 256"),
                    ("Pixel format", "BC3 (DXT5)"),
                    ("Mip levels", "10"),
                    ("Frames", "4"),
                    ("Version", "7.2"),
                ],
            ),
            (
                astc,
                "ASTC texture",
                vec![("Dimensions", "256 × 64"), ("Block size", "6 × 5")],
            ),
            (
                basis,
                "Basis Universal texture",
                vec![
                    ("Dimensions", "64 × 32"),
                    ("Pixel format", "UASTC"),
                    ("Texture type", "2D"),
                    ("Images", "1"),
                ],
            ),
            (
                crn,
                "Crunch texture",
                vec![
                    ("Dimensions", "64 × 32"),
                    ("Pixel format", "BC3 (DXT5)"),
                    ("Mip levels", "7"),
                    ("Faces", "6"),
                ],
            ),
            (
                exr,
                "OpenEXR image",
                vec![
                    ("Dimensions", "64 × 32"),
                    ("Pixel format", "B, G, R (16-bit float)"),
                    ("Compression", "PIZ"),
                    ("Layout", "Tiled"),
                ],
            ),
        ]
    }

    #[test]
    fn formats_that_are_only_named() {
        for (file, format, expected) in named_only() {
            let info = look(&file, "").unwrap();
            assert_eq!(info.format, format);
            assert_eq!(info.preview, AssetPreview::None);
            assert_eq!(facts(&info), expected, "{format}");
            assert!(decode(&file, "").is_err());
        }
    }

    /// Whatever the bytes, nothing panics, and a preview is offered exactly
    /// when the header is one [`decode`] accepts.
    #[test]
    fn damaged_files_do_not_panic() {
        let mut files: Vec<Vec<u8>> = named_only().into_iter().map(|(file, ..)| file).collect();
        let hdr = b"#?RGBE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 8\n\x02\x02\0\x08\x88\x01\x88\x02\x88\x03\x88\x80";
        files.push(hdr.to_vec());
        files.push(b"qoif\0\0\0\x05\0\0\0\x01\x04\0\xFE\x01\x02\x03\x85\x11\x50\xC1".to_vec());
        files.push(b"P6 2 2 255 abcdefghijkl".to_vec());
        files.push(b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 2\nMAXVAL 9\nENDHDR\nab".to_vec());
        files.push(tga(
            10,
            (5, 2),
            32,
            0x28,
            &[0x86, 1, 2, 3, 4, 0x82, 5, 6, 7, 8],
        ));
        files.push(tga(2, (2, 2), 16, 1, &[9; 8]));
        files.push(dds(b"DXT5", (5, 5), &[0x5A; 64]));
        files.push(dx10(98, (5, 5), &[0x5A; 64]));
        files.push(masked_dds(
            0x41,
            32,
            [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000],
            (2, 2),
            &[7; 16],
        ));
        let check = |bytes: &[u8]| {
            let info = look(bytes, "tga");
            let decoded = decode(bytes, "tga");
            let offered = info.is_some_and(|info| info.preview == AssetPreview::Texture);
            assert!(offered || decoded.is_err());
            let headed = probe(
                &bytes[..bytes.len().min(HEAD_BYTES)],
                &bytes[bytes.len().saturating_sub(TAIL_BYTES)..],
                bytes.len() as u64,
                "tga",
            );
            assert_eq!(offered, headed.is_some_and(|found| found.plan.is_ok()));
        };
        for file in files {
            check(&file);
            for end in 0..file.len() {
                check(&file[..end]);
            }
            let mut state = 0x2545_F491u32;
            for _ in 0..400 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let mut bad = file.clone();
                let at = (state >> 8) as usize % bad.len();
                bad[at] = (state >> 24) as u8;
                check(&bad);
            }
        }
    }
}
