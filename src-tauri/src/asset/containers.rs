// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GPU texture containers: VTF, KTX, KTX2, PVR and ASTC files.
//!
//! [`probe`] reads the header through a [`Source`] and is the only place that
//! says whether a file can be decoded; [`can_decode`] and [`decode`] both ask
//! it. What comes out is the top mip of the first frame, face, layer and slice.

use super::texture::{block_texels, check_size, Block, Decoded, ENDS_EARLY};
use super::{field, Source};
use std::io::{Cursor, Read};

const DAMAGED: &str = "The texture header is damaged.";
const NOT_SHOWN: &str = "This texture's pixel format cannot be previewed.";
/// Most metadata read to learn which way up a texture is.
const MAX_METADATA: usize = 256 * 1024;
/// Texels in the largest block, ASTC 12 × 12.
const MAX_TEXELS: usize = 144;

type Texel = [u8; 4];

pub(super) fn can_decode(src: &mut Source, _ext: &str) -> bool {
    matches!(probe(src), Some(Ok(_)))
}

/// `None` when the file is not one of these containers.
pub(super) fn decode(bytes: &[u8], _ext: &str) -> Option<Result<Decoded, String>> {
    let mut reader = Cursor::new(bytes);
    let plan = probe(&mut Source::new(&mut reader).ok()?)?;
    Some(plan.and_then(|plan| run(bytes, &plan)))
}

/// Where the picture is and how to turn it into straight RGBA.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    width: u32,
    height: u32,
    codec: Codec,
    at: u64,
    /// Length of the ZLIB stream at `at`, when the level is compressed.
    zlib: Option<u64>,
    /// Rows of uncompressed pixels start on a multiple of this.
    row_align: u64,
    flip_x: bool,
    flip_y: bool,
    swizzle: Option<[u8; 4]>,
    premultiplied: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    /// One byte per channel, named in the order they are stored: `r`, `g`, `b`,
    /// `a`, `l` for brightness, `x` for a byte that means nothing.
    Bytes(&'static [u8]),
    /// Channels packed in 16 bits: red, green, blue, alpha.
    Packed([u16; 4]),
    Bc(Block),
    /// BC1 whose fourth colour is black, not transparent.
    Bc1Opaque,
    Etc(Etc),
    Astc {
        width: u32,
        height: u32,
        srgb: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Etc {
    Rgb,
    /// One bit of alpha.
    Punch,
    Rgba,
    R11,
    Rg11,
}

impl Codec {
    /// Width and height of a block, and its size in bytes.
    fn block(self) -> (u32, u32, u32) {
        match self {
            Self::Bytes(channels) => (1, 1, channels.len() as u32),
            Self::Packed(_) => (1, 1, 2),
            Self::Bc(block) => (4, 4, block.bytes() as u32),
            Self::Bc1Opaque | Self::Etc(Etc::Rgb | Etc::Punch | Etc::R11) => (4, 4, 8),
            Self::Etc(_) => (4, 4, 16),
            Self::Astc { width, height, .. } => (width, height, 16),
        }
    }

    fn row_bytes(self, width: u32, align: u64) -> u64 {
        let (across, _, size) = self.block();
        (u64::from(width.div_ceil(across)) * u64::from(size)).next_multiple_of(align)
    }

    /// Bytes of one picture; the sides are at most 32 bits, so this fits.
    fn bytes(self, width: u32, height: u32, align: u64) -> u64 {
        let rows = u64::from(height.div_ceil(self.block().1));
        self.row_bytes(width, align).saturating_mul(rows)
    }

    fn red_only(self) -> bool {
        matches!(
            self,
            Self::Bytes(b"r") | Self::Bc(Block::Bc4) | Self::Etc(Etc::R11)
        )
    }
}

impl Plan {
    fn new(width: u32, height: u32, codec: Codec, at: u64) -> Self {
        Self {
            width,
            height,
            codec,
            at,
            zlib: None,
            row_align: 1,
            flip_x: false,
            flip_y: false,
            swizzle: None,
            premultiplied: false,
        }
    }

    fn needed(&self) -> u64 {
        self.codec.bytes(self.width, self.height, self.row_align)
    }

    /// The last checks every container shares.
    fn checked(self, len: u64) -> Result<Self, String> {
        check_size(self.width, self.height)?;
        let stored = self.zlib.unwrap_or_else(|| self.needed());
        match self.at.checked_add(stored) {
            Some(end) if end <= len => Ok(self),
            _ => Err(ENDS_EARLY.into()),
        }
    }
}

fn probe(src: &mut Source) -> Option<Result<Plan, String>> {
    const KTX1: &[u8] = b"\xABKTX 11\xBB\r\n\x1A\n";
    const KTX2: &[u8] = b"\xABKTX 20\xBB\r\n\x1A\n";
    let head = src.head().to_vec();
    let found = if head.starts_with(b"VTF\0") {
        probe_vtf(&head, src)
    } else if head.starts_with(KTX1) {
        probe_ktx1(&head, src)
    } else if head.starts_with(KTX2) {
        probe_ktx2(&head, src)
    } else if head.starts_with(b"PVR\x03") {
        probe_pvr(&head, src)
    } else if head.starts_with(&[0x13, 0xAB, 0xA1, 0x5C]) {
        probe_astc(&head)
    } else {
        return None;
    };
    let len = src.len();
    Some(found.and_then(|plan| plan.checked(len)))
}

// ---- VTF ----

fn vtf_codec(format: u32, cutout: bool) -> Option<Codec> {
    Some(match format {
        0 => Codec::Bytes(b"rgba"),
        1 => Codec::Bytes(b"abgr"),
        2 => Codec::Bytes(b"rgb"),
        3 => Codec::Bytes(b"bgr"),
        // The names give the channels from the low bits up.
        4 => Codec::Packed([0x001F, 0x07E0, 0xF800, 0]),
        5 => Codec::Bytes(b"l"),
        6 => Codec::Bytes(b"la"),
        8 => Codec::Bytes(b"a"),
        // 11, ARGB8888, is left out: tools disagree about its byte order.
        12 => Codec::Bytes(b"bgra"),
        13 if !cutout => Codec::Bc1Opaque,
        13 | 20 => Codec::Bc(Block::Bc1),
        14 => Codec::Bc(Block::Bc2),
        15 => Codec::Bc(Block::Bc3),
        16 => Codec::Bytes(b"bgrx"),
        17 => Codec::Packed([0xF800, 0x07E0, 0x001F, 0]),
        18 => Codec::Packed([0x7C00, 0x03E0, 0x001F, 0]),
        19 => Codec::Packed([0x0F00, 0x00F0, 0x000F, 0xF000]),
        21 => Codec::Packed([0x7C00, 0x03E0, 0x001F, 0x8000]),
        _ => return None,
    })
}

fn probe_vtf(head: &[u8], src: &mut Source) -> Result<Plan, String> {
    const ONE_BIT_ALPHA: u32 = 0x1000;
    const ENVIRONMENT_MAP: u32 = 0x4000;
    let word = |at| field::u32le(head, at).ok_or(DAMAGED);
    let short = |at| field::u16le(head, at).map(u32::from).ok_or(DAMAGED);
    let byte = |at: usize| head.get(at).copied().map(u32::from).ok_or(DAMAGED);
    let minor = word(8)?;
    if word(4)? != 7 || minor > 5 {
        return Err("This version of VTF cannot be previewed.".into());
    }
    let header = u64::from(word(12)?);
    let (width, height, flags) = (short(16)?, short(18)?, word(20)?);
    let frames = short(24)?.max(1);
    // Depth joined the header in 7.2 and the resource list in 7.3.
    let depth = if minor >= 2 { short(63)?.max(1) } else { 1 };
    let mips = byte(56)?;
    let least = match minor {
        0 | 1 => 63,
        2 => 65,
        _ => 80,
    };
    if header < least || header > src.len() || !(1..=16).contains(&mips) {
        return Err(DAMAGED.into());
    }
    check_size(width, height)?;
    let codec = vtf_codec(word(52)?, flags & ONE_BIT_ALPHA != 0).ok_or(NOT_SHOWN)?;
    let start = if minor >= 3 {
        vtf_picture(head, header)?
    } else {
        let (across, down) = (byte(61)?, byte(62)?);
        let thumbnail = if across == 0 || down == 0 || word(57)? == u32::MAX {
            0
        } else {
            vtf_codec(word(57)?, false)
                .ok_or(NOT_SHOWN)?
                .bytes(across, down, 1)
        };
        header + thumbnail
    };
    let cube = flags & ENVIRONMENT_MAP != 0;
    // Until 7.5 a cube map also carried a sphere map, unless the start frame
    // says otherwise.
    let faces = match (cube, minor < 5 && short(26)? != 0xFFFF) {
        (true, true) => 7,
        (true, false) => 6,
        _ => 1,
    };
    // The smallest mip comes first, each with every frame, face and slice.
    let mut at = start;
    for mip in 1..mips {
        let side = |full: u32| (full >> mip).max(1);
        let images = u64::from(frames) * faces * u64::from(side(depth));
        at = codec
            .bytes(side(width), side(height), 1)
            .checked_mul(images)
            .and_then(|bytes| at.checked_add(bytes))
            .ok_or(ENDS_EARLY)?;
    }
    if cube && minor < 3 {
        // The picture data runs to the end, so the face count can be proved.
        let top = codec
            .bytes(width, height, 1)
            .checked_mul(u64::from(frames) * faces * u64::from(depth));
        if top.and_then(|top| at.checked_add(top)) != Some(src.len()) {
            return Err("The size of this cube map does not match its header.".into());
        }
    }
    Ok(Plan::new(width, height, codec, at))
}

/// Finds the full-size picture in the resource list of VTF 7.3 and later.
fn vtf_picture(head: &[u8], header: u64) -> Result<u64, String> {
    let count = field::u32le(head, 68).ok_or(DAMAGED)?;
    if count > 32 || 80 + u64::from(count) * 8 > header {
        return Err(DAMAGED.into());
    }
    for at in (80..).step_by(8).take(count as usize) {
        if head.get(at..at + 3) == Some(&[0x30, 0, 0]) {
            let start = u64::from(field::u32le(head, at + 4).ok_or(DAMAGED)?);
            return if start < header {
                Err(DAMAGED.into())
            } else {
                Ok(start)
            };
        }
    }
    Err("The texture file holds no picture.".into())
}

// ---- KTX ----

/// The 2D ASTC footprints, in the order every container numbers them.
const ASTC_SIZES: [(u32, u32); 14] = [
    (4, 4),
    (5, 4),
    (5, 5),
    (6, 5),
    (6, 6),
    (8, 5),
    (8, 6),
    (8, 8),
    (10, 5),
    (10, 6),
    (10, 8),
    (10, 10),
    (12, 10),
    (12, 12),
];

fn astc_codec(index: u32, srgb: bool) -> Option<Codec> {
    let &(width, height) = ASTC_SIZES.get(index as usize)?;
    Some(Codec::Astc {
        width,
        height,
        srgb,
    })
}

/// Reads the metadata block and hands each key and value to `each`.
fn key_values(
    src: &mut Source,
    at: u64,
    len: u32,
    word: fn(&[u8], usize) -> Option<u32>,
    mut each: impl FnMut(&[u8], &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    if len == 0 {
        return Ok(());
    }
    let len = len as usize;
    if len > MAX_METADATA {
        return Err("The texture has too much metadata to preview.".into());
    }
    let data = src.read_at(at, len).ok_or(ENDS_EARLY)?;
    let mut rest = data.as_slice();
    while rest.len() >= 4 {
        let size = word(rest, 0).ok_or(DAMAGED)? as usize;
        let entry = size
            .checked_add(4)
            .and_then(|end| rest.get(4..end))
            .ok_or(DAMAGED)?;
        let split = entry.iter().position(|&b| b == 0).ok_or(DAMAGED)?;
        let (key, value) = entry.split_at(split);
        each(key, value.get(1..).unwrap_or_default())?;
        // The last entry may leave its padding out.
        let next = (4 + size).next_multiple_of(4).min(rest.len());
        rest = rest.get(next..).unwrap_or_default();
    }
    Ok(())
}

fn gl_codec(kind: u32, format: u32, internal: u32) -> Option<Codec> {
    const UNSIGNED_BYTE: u32 = 0x1401;
    if kind == UNSIGNED_BYTE {
        return Some(Codec::Bytes(match format {
            0x1903 => b"r",
            0x8227 => b"rg",
            0x1907 => b"rgb",
            0x1908 => b"rgba",
            0x80E0 => b"bgr",
            0x80E1 => b"bgra",
            0x1906 => b"a",
            0x1909 => b"l",
            0x190A => b"la",
            _ => return None,
        }));
    }
    if kind != 0 || format != 0 {
        return None;
    }
    Some(match internal {
        0x83F0 | 0x8C4C => Codec::Bc1Opaque,
        0x83F1 | 0x8C4D => Codec::Bc(Block::Bc1),
        0x83F2 | 0x8C4E => Codec::Bc(Block::Bc2),
        0x83F3 | 0x8C4F => Codec::Bc(Block::Bc3),
        0x8DBB => Codec::Bc(Block::Bc4),
        0x8DBD => Codec::Bc(Block::Bc5),
        0x8E8C | 0x8E8D => Codec::Bc(Block::Bc7),
        0x8D64 | 0x9274 | 0x9275 => Codec::Etc(Etc::Rgb),
        0x9276 | 0x9277 => Codec::Etc(Etc::Punch),
        0x9278 | 0x9279 => Codec::Etc(Etc::Rgba),
        0x9270 => Codec::Etc(Etc::R11),
        0x9272 => Codec::Etc(Etc::Rg11),
        0x93B0..=0x93BD => astc_codec(internal - 0x93B0, false)?,
        0x93D0..=0x93DD => astc_codec(internal - 0x93D0, true)?,
        _ => return None,
    })
}

fn probe_ktx1(head: &[u8], src: &mut Source) -> Result<Plan, String> {
    let word: fn(&[u8], usize) -> Option<u32> = match head.get(12..16) {
        Some([1, 2, 3, 4]) => field::u32le,
        Some([4, 3, 2, 1]) => field::u32be,
        _ => return Err(DAMAGED.into()),
    };
    let get = |at| word(head, at).ok_or(DAMAGED);
    // One-dimensional textures store a height of zero.
    let (width, height) = (get(36)?, get(40)?.max(1));
    let (depth, layers, faces) = (get(44)?.max(1), get(48)?, get(52)?);
    if !matches!(faces, 1 | 6) {
        return Err(DAMAGED.into());
    }
    check_size(width, height)?;
    let codec = gl_codec(get(16)?, get(24)?, get(28)?).ok_or(NOT_SHOWN)?;
    let metadata = get(60)?;
    let sized = 64 + u64::from(metadata);
    let mut plan = Plan::new(width, height, codec, sized + 4);
    if matches!(codec, Codec::Bytes(_)) {
        plan.row_align = 4;
    }
    key_values(src, 64, metadata, word, |key, value| {
        if key == b"KTXorientation" {
            plan.flip_x = value.windows(3).any(|w| w == b"S=l");
            plan.flip_y = value.windows(3).any(|w| w == b"T=u");
        }
        Ok(())
    })?;
    // The size of the level, but of one face for a cube map with no layers.
    let faces = if layers == 0 { 1 } else { u64::from(faces) };
    let images = u64::from(depth).checked_mul(u64::from(layers.max(1)) * faces);
    let stated = src
        .read_at(sized, 4)
        .and_then(|raw| word(&raw, 0))
        .ok_or(ENDS_EARLY)?;
    if images.and_then(|n| n.checked_mul(plan.needed())) != Some(u64::from(stated)) {
        return Err("The picture's size does not match its header.".into());
    }
    Ok(plan)
}

fn vulkan_codec(format: u32) -> Option<Codec> {
    Some(match format {
        9 | 15 => Codec::Bytes(b"r"),
        16 | 22 => Codec::Bytes(b"rg"),
        23 | 29 => Codec::Bytes(b"rgb"),
        30 | 36 => Codec::Bytes(b"bgr"),
        37 | 43 => Codec::Bytes(b"rgba"),
        44 | 50 => Codec::Bytes(b"bgra"),
        131 | 132 => Codec::Bc1Opaque,
        133 | 134 => Codec::Bc(Block::Bc1),
        135 | 136 => Codec::Bc(Block::Bc2),
        137 | 138 => Codec::Bc(Block::Bc3),
        139 => Codec::Bc(Block::Bc4),
        141 => Codec::Bc(Block::Bc5),
        145 | 146 => Codec::Bc(Block::Bc7),
        147 | 148 => Codec::Etc(Etc::Rgb),
        149 | 150 => Codec::Etc(Etc::Punch),
        151 | 152 => Codec::Etc(Etc::Rgba),
        153 => Codec::Etc(Etc::R11),
        155 => Codec::Etc(Etc::Rg11),
        157..=184 => astc_codec((format - 157) / 2, format.is_multiple_of(2))?,
        _ => return None,
    })
}

fn probe_ktx2(head: &[u8], src: &mut Source) -> Result<Plan, String> {
    let get = |at| field::u32le(head, at).ok_or(DAMAGED);
    let long = |at| field::u64le(head, at).ok_or(DAMAGED);
    let (width, height) = (get(20)?, get(24)?.max(1));
    let (depth, layers, faces) = (get(28)?.max(1), get(32)?.max(1), get(36)?);
    if !matches!(faces, 1 | 6) {
        return Err(DAMAGED.into());
    }
    check_size(width, height)?;
    let codec = vulkan_codec(get(12)?).ok_or(NOT_SHOWN)?;
    let scheme = get(44)?;
    if !matches!(scheme, 0 | 3) {
        return Err("This kind of KTX2 compression cannot be previewed.".into());
    }
    // The level index follows the header, largest level first.
    let (at, stored, unpacked) = (long(80)?, long(88)?, long(96)?);
    let mut plan = Plan::new(width, height, codec, at);
    let total = u64::from(depth)
        .checked_mul(u64::from(layers))
        .and_then(|n| n.checked_mul(u64::from(faces)))
        .and_then(|n| n.checked_mul(plan.needed()));
    if total != Some(unpacked) || (scheme == 0 && stored != unpacked) {
        return Err("The picture's size does not match its header.".into());
    }
    plan.zlib = (scheme == 3).then_some(stored);
    let (described, described_len) = (get(48)?, get(52)?);
    if described_len >= 16 {
        let flags = src
            .read_at(u64::from(described) + 15, 1)
            .ok_or(ENDS_EARLY)?;
        plan.premultiplied = flags.first().is_some_and(|flags| flags & 1 != 0);
    }
    key_values(
        src,
        get(56)?.into(),
        get(60)?,
        field::u32le,
        |key, value| {
            match key {
                b"KTXorientation" => {
                    plan.flip_x = value.first() == Some(&b'l');
                    plan.flip_y = value.get(1) == Some(&b'u');
                }
                b"KTXswizzle" => {
                    let letters = value.first_chunk::<4>().ok_or(DAMAGED)?;
                    if !letters.iter().all(|c| b"rgba01".contains(c)) {
                        return Err(DAMAGED.into());
                    }
                    plan.swizzle = Some(*letters);
                }
                _ => {}
            }
            Ok(())
        },
    )?;
    Ok(plan)
}

// ---- PVR ----

/// `None` for PVRTC and everything else that is not decoded.
fn pvr_codec(format: u64) -> Option<Codec> {
    if format >> 32 != 0 {
        // Four channel letters, then the bits of each.
        const LAYOUTS: [&[u8]; 11] = [
            b"rgba", b"bgra", b"argb", b"abgr", b"bgrx", b"rgbx", b"rgb", b"bgr", b"rg", b"r", b"a",
        ];
        const GREY: [&[u8]; 2] = [b"l", b"la"];
        let named = |layout: &&[u8]| {
            let mut wanted = [0; 8];
            for (at, &letter) in layout.iter().enumerate() {
                wanted[at] = letter;
                wanted[at + 4] = 8;
            }
            u64::from_le_bytes(wanted) == format
        };
        let layout = LAYOUTS.into_iter().chain(GREY).find(named)?;
        return Some(Codec::Bytes(layout));
    }
    Some(match format {
        6 | 22 => Codec::Etc(Etc::Rgb),
        7 => Codec::Bc(Block::Bc1),
        8 | 9 => Codec::Bc(Block::Bc2),
        10 | 11 => Codec::Bc(Block::Bc3),
        12 => Codec::Bc(Block::Bc4),
        13 => Codec::Bc(Block::Bc5),
        15 => Codec::Bc(Block::Bc7),
        23 => Codec::Etc(Etc::Rgba),
        24 => Codec::Etc(Etc::Punch),
        25 => Codec::Etc(Etc::R11),
        26 => Codec::Etc(Etc::Rg11),
        27..=40 => astc_codec(format as u32 - 27, false)?,
        _ => return None,
    })
}

fn probe_pvr(head: &[u8], src: &mut Source) -> Result<Plan, String> {
    let get = |at| field::u32le(head, at).ok_or(DAMAGED);
    let format = field::u64le(head, 8).ok_or(DAMAGED)?;
    let (height, width) = (get(24)?, get(28)?);
    check_size(width, height)?;
    let mut codec = pvr_codec(format).ok_or(NOT_SHOWN)?;
    // Zero is unsigned and normalised; the rest are signed, integer or float.
    if get(20)? != 0 {
        return Err(NOT_SHOWN.into());
    }
    if let Codec::Astc { srgb, .. } = &mut codec {
        *srgb = get(16)? == 1;
    }
    let metadata = get(48)?;
    let mut plan = Plan::new(width, height, codec, 52 + u64::from(metadata));
    plan.premultiplied = get(4)? & 2 != 0 || matches!(format, 8 | 10);
    if metadata as usize > MAX_METADATA {
        return Err("The texture has too much metadata to preview.".into());
    }
    let data = src.read_at(52, metadata as usize).ok_or(ENDS_EARLY)?;
    let mut rest = data.as_slice();
    while rest.len() >= 12 {
        let (Some(key), Some(size)) = (field::u32le(rest, 4), field::u32le(rest, 8)) else {
            break;
        };
        let end = (size as usize).checked_add(12).ok_or(DAMAGED)?;
        let value = rest.get(12..end).ok_or(DAMAGED)?;
        if rest.starts_with(b"PVR\x03") && key == 3 {
            plan.flip_x = value.first().is_some_and(|&v| v != 0);
            plan.flip_y = value.get(1).is_some_and(|&v| v != 0);
        }
        rest = rest.get(end..).unwrap_or_default();
    }
    Ok(plan)
}

// ---- ASTC files ----

fn probe_astc(head: &[u8]) -> Result<Plan, String> {
    let side = |at: usize| match head.get(at..at + 3) {
        Some(&[a, b, c]) => Ok(u32::from_le_bytes([a, b, c, 0])),
        _ => Err(DAMAGED),
    };
    let (width, height, depth) = (side(7)?, side(10)?, side(13)?);
    let Some(&[across, down, deep]) = head.get(4..7) else {
        return Err(DAMAGED.into());
    };
    if deep != 1 || depth > 1 {
        return Err("Three-dimensional ASTC textures cannot be previewed.".into());
    }
    let index = ASTC_SIZES
        .iter()
        .position(|&size| size == (u32::from(across), u32::from(down)))
        .ok_or(DAMAGED)?;
    let codec = astc_codec(index as u32, false).ok_or(DAMAGED)?;
    Ok(Plan::new(width, height, codec, 16))
}

// ---- Decoding ----

fn run(bytes: &[u8], plan: &Plan) -> Result<Decoded, String> {
    let needed = usize::try_from(plan.needed()).map_err(|_| ENDS_EARLY)?;
    let at = usize::try_from(plan.at).map_err(|_| ENDS_EARLY)?;
    let rest = bytes.get(at..).ok_or(ENDS_EARLY)?;
    let unpacked;
    let raw = match plan.zlib {
        None => rest.get(..needed).ok_or(ENDS_EARLY)?,
        Some(len) => {
            let packed = usize::try_from(len)
                .ok()
                .and_then(|len| rest.get(..len))
                .ok_or(ENDS_EARLY)?;
            unpacked = inflate(packed, needed)?;
            &unpacked
        }
    };
    let (width, height) = (plan.width as usize, plan.height as usize);
    // The size has passed `check_size`.
    let mut rgba = vec![0u8; width * height * 4];
    let pixels = rgba.as_chunks_mut::<4>().0;
    match plan.codec {
        Codec::Bytes(channels) => {
            let stride = plan.codec.row_bytes(plan.width, plan.row_align) as usize;
            for (row, out) in raw.chunks(stride).zip(pixels.chunks_mut(width)) {
                for (stored, pixel) in row.chunks_exact(channels.len()).zip(out) {
                    *pixel = gather(channels, stored);
                }
            }
        }
        Codec::Packed(masks) => {
            for (stored, pixel) in raw.as_chunks::<2>().0.iter().zip(pixels.iter_mut()) {
                let value = u16::from_le_bytes(*stored);
                let [r, g, b, a] = masks.map(|mask| widen(value, mask));
                *pixel = [r, g, b, if masks[3] == 0 { 255 } else { a }];
            }
        }
        Codec::Bc(block) => blocks(raw, plan, pixels, |raw, out| {
            copy(out, &block_texels(raw, block).ok_or(ENDS_EARLY)?)
        })?,
        Codec::Bc1Opaque => blocks(raw, plan, pixels, |raw, out| {
            let mut texels = block_texels(raw, Block::Bc1).ok_or(ENDS_EARLY)?;
            texels.iter_mut().for_each(|texel| texel[3] = 255);
            copy(out, &texels)
        })?,
        Codec::Etc(kind) => blocks(raw, plan, pixels, |raw, out| {
            copy(out, &etc_texels(raw, kind).ok_or(ENDS_EARLY)?)
        })?,
        Codec::Astc {
            width,
            height,
            srgb,
        } => {
            let shape = AstcShape::new(width as usize, height as usize, srgb);
            blocks(raw, plan, pixels, |raw, out| {
                let raw = raw.try_into().map_err(|_| ENDS_EARLY)?;
                astc_texels(u128::from_le_bytes(raw), &shape, out)
            })?;
        }
    }
    finish(plan, pixels);
    Ok(Decoded {
        width: plan.width,
        height: plan.height,
        rgba,
    })
}

fn inflate(packed: &[u8], needed: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    // One byte more than the picture, so that a stream holding only the picture
    // is read to its end and its checksum is verified.
    flate2::read::ZlibDecoder::new(packed)
        .take(needed as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| "The compressed picture is damaged.")?;
    if out.len() < needed {
        return Err(ENDS_EARLY.into());
    }
    out.truncate(needed);
    Ok(out)
}

fn gather(channels: &[u8], stored: &[u8]) -> Texel {
    let mut pixel = [0, 0, 0, 255];
    for (channel, &value) in channels.iter().zip(stored) {
        match channel {
            b'r' => pixel[0] = value,
            b'g' => pixel[1] = value,
            b'b' => pixel[2] = value,
            b'a' => pixel[3] = value,
            b'l' => pixel[..3].fill(value),
            _ => {}
        }
    }
    pixel
}

/// The masked bits of `value` as eight.
fn widen(value: u16, mask: u16) -> u8 {
    let shift = mask.trailing_zeros().min(15);
    let (value, max) = (u32::from((value & mask) >> shift), u32::from(mask >> shift));
    ((value * 255 + max / 2) / max.max(1)) as u8
}

fn copy(out: &mut [Texel; MAX_TEXELS], texels: &[Texel; 16]) -> Result<(), String> {
    out[..16].copy_from_slice(texels);
    Ok(())
}

/// Runs `texels` over every block, dropping what falls outside the picture.
fn blocks(
    raw: &[u8],
    plan: &Plan,
    pixels: &mut [Texel],
    mut texels: impl FnMut(&[u8], &mut [Texel; MAX_TEXELS]) -> Result<(), String>,
) -> Result<(), String> {
    let (across, down, size) = plan.codec.block();
    let (across, down) = (across as usize, down as usize);
    let width = plan.width as usize;
    let per_row = width.div_ceil(across);
    let mut out = [[0; 4]; MAX_TEXELS];
    for (index, block) in raw.chunks_exact(size as usize).enumerate() {
        texels(block, &mut out)?;
        let (left, top) = (index % per_row * across, index / per_row * down);
        let keep = across.min(width - left);
        for (row, line) in out.chunks_exact(across).take(down).enumerate() {
            let start = (top + row) * width + left;
            if let Some(place) = pixels.get_mut(start..start + keep) {
                place.copy_from_slice(&line[..keep]);
            }
        }
    }
    Ok(())
}

/// Channel order, alpha and orientation, as the file describes them.
fn finish(plan: &Plan, pixels: &mut [Texel]) {
    let red_only = plan.codec.red_only();
    // One channel is easier to read as grey than as red.
    let order = match plan.swizzle {
        Some(order) => order,
        None if red_only => *b"rrr1",
        None => *b"rgba",
    };
    if order != *b"rgba" {
        for pixel in pixels.iter_mut() {
            let [r, g, b, a] = *pixel;
            let (g, b) = if red_only { (0, 0) } else { (g, b) };
            *pixel = order.map(|letter| match letter {
                b'r' => r,
                b'g' => g,
                b'b' => b,
                b'a' => a,
                b'1' => 255,
                _ => 0,
            });
        }
    }
    if plan.premultiplied {
        for [r, g, b, a] in pixels.iter_mut() {
            let full = u32::from(*a);
            for channel in [r, g, b] {
                let scaled = u32::from(*channel) * 255 + full / 2;
                // Under no alpha at all the colour cannot be told.
                if let Some(straight) = scaled.checked_div(full) {
                    *channel = straight.min(255) as u8;
                }
            }
        }
    }
    let width = plan.width as usize;
    if plan.flip_x {
        pixels.chunks_mut(width).for_each(<[Texel]>::reverse);
    }
    if plan.flip_y {
        pixels.reverse();
        pixels.chunks_mut(width).for_each(<[Texel]>::reverse);
    }
}

// ---- ETC ----

const ETC_STEPS: [[i32; 2]; 8] = [
    [2, 8],
    [5, 17],
    [9, 29],
    [13, 42],
    [18, 60],
    [24, 80],
    [33, 106],
    [47, 183],
];

const ETC_DISTANCES: [i32; 8] = [3, 6, 11, 16, 23, 32, 41, 64];

const EAC_STEPS: [[i32; 8]; 16] = [
    [-3, -6, -9, -15, 2, 5, 8, 14],
    [-3, -7, -10, -13, 2, 6, 9, 12],
    [-2, -5, -8, -13, 1, 4, 7, 12],
    [-2, -4, -6, -13, 1, 3, 5, 12],
    [-3, -6, -8, -12, 2, 5, 7, 11],
    [-3, -7, -9, -11, 2, 6, 8, 10],
    [-4, -7, -8, -11, 3, 6, 7, 10],
    [-3, -5, -8, -11, 2, 4, 7, 10],
    [-2, -6, -8, -10, 1, 5, 7, 9],
    [-2, -5, -8, -10, 1, 4, 7, 9],
    [-2, -4, -8, -10, 1, 3, 7, 9],
    [-2, -5, -7, -10, 1, 4, 6, 9],
    [-3, -4, -7, -10, 2, 3, 6, 9],
    [-1, -2, -3, -10, 0, 1, 2, 9],
    [-4, -6, -8, -9, 3, 5, 7, 8],
    [-3, -5, -7, -9, 2, 4, 6, 8],
];

/// `n` bits of `block` from bit `at` up.
fn bits(block: u64, at: u32, n: u32) -> i32 {
    (block >> at & ((1 << n) - 1)) as i32
}

fn etc_texels(raw: &[u8], kind: Etc) -> Option<[Texel; 16]> {
    let first = field::u64be(raw, 0)?;
    Some(match kind {
        Etc::Rgb => etc_colour(first, false),
        Etc::Punch => etc_colour(first, true),
        Etc::Rgba => {
            let mut texels = etc_colour(field::u64be(raw, 8)?, false);
            for (texel, alpha) in texels.iter_mut().zip(eac_alpha(first)) {
                texel[3] = alpha;
            }
            texels
        }
        Etc::R11 => eac_eleven(first).map(|r| [r, 0, 0, 255]),
        Etc::Rg11 => {
            let mut texels = eac_eleven(first).map(|r| [r, 0, 0, 255]);
            for (texel, green) in texels.iter_mut().zip(eac_eleven(field::u64be(raw, 8)?)) {
                texel[1] = green;
            }
            texels
        }
    })
}

/// The step of each texel, in rows; the block stores columns.
fn eac_steps(block: u64) -> [i32; 16] {
    let table = &EAC_STEPS[bits(block, 48, 4) as usize];
    std::array::from_fn(|texel| {
        let stored = (texel % 4 * 4 + texel / 4) as u32;
        table[bits(block, 45 - stored * 3, 3) as usize]
    })
}

fn eac_alpha(block: u64) -> [u8; 16] {
    let (base, scale) = (bits(block, 56, 8), bits(block, 52, 4));
    eac_steps(block).map(|step| (base + step * scale).clamp(0, 255) as u8)
}

/// Eleven-bit EAC, rounded to eight.
fn eac_eleven(block: u64) -> [u8; 16] {
    let base = bits(block, 56, 8) * 8 + 4;
    let scale = match bits(block, 52, 4) {
        0 => 1,
        n => n * 8,
    };
    eac_steps(block).map(|step| {
        let value = (base + step * scale).clamp(0, 2047);
        ((value * 255 + 1023) / 2047) as u8
    })
}

fn shade(colour: [i32; 3], by: i32) -> Texel {
    let [r, g, b] = colour.map(|channel| (channel + by).clamp(0, 255) as u8);
    [r, g, b, 255]
}

/// ETC1 and the ETC2 colour block, which hides three more modes in the values
/// ETC1 could not use. `punch` is the variant with one bit of alpha.
fn etc_colour(block: u64, punch: bool) -> [Texel; 16] {
    let flagged = bits(block, 33, 1) == 1;
    // With one-bit alpha the flag means opaque and blocks are always
    // differential.
    let (differential, clear) = (flagged || punch, punch && !flagged);
    let index = |x: usize, y: usize| {
        let at = (x * 4 + y) as u32;
        bits(block, 16 + at, 1) as usize * 2 + bits(block, at, 1) as usize
    };
    let four = |v: i32| v * 17;
    let five = |v: i32| v << 3 | v >> 2;
    let (first, second);
    if differential {
        let base = [59, 51, 43].map(|at| bits(block, at, 5));
        let delta = [56, 48, 40].map(|at| (bits(block, at, 3) ^ 4) - 4);
        let sum: [i32; 3] = std::array::from_fn(|c| base[c] + delta[c]);
        let paint = match sum.map(|v| (0..32).contains(&v)) {
            [true, true, true] => None,
            [false, ..] => Some(etc_t(block)),
            [_, false, _] => Some(etc_h(block)),
            _ => return etc_planar(block),
        };
        if let Some(paint) = paint {
            return std::array::from_fn(|texel| match index(texel % 4, texel / 4) {
                2 if clear => [0; 4],
                chosen => paint[chosen],
            });
        }
        (first, second) = (base.map(five), sum.map(five));
    } else {
        first = [60, 52, 44].map(|at| four(bits(block, at, 4)));
        second = [56, 48, 40].map(|at| four(bits(block, at, 4)));
    }
    let tables = [37, 34].map(|at| ETC_STEPS[bits(block, at, 3) as usize]);
    let flipped = bits(block, 32, 1) == 1;
    std::array::from_fn(|texel| {
        let (x, y) = (texel % 4, texel / 4);
        let half = usize::from(if flipped { y > 1 } else { x > 1 });
        let [small, large] = tables[half];
        let small = if clear { 0 } else { small };
        let by = match index(x, y) {
            0 => small,
            1 => large,
            2 if clear => return [0; 4],
            2 => -small,
            _ => -large,
        };
        shade([first, second][half], by)
    })
}

fn etc_t(block: u64) -> [Texel; 4] {
    let first = [
        bits(block, 59, 2) << 2 | bits(block, 56, 2),
        bits(block, 52, 4),
        bits(block, 48, 4),
    ]
    .map(|v| v * 17);
    let second = [44, 40, 36].map(|at| bits(block, at, 4) * 17);
    let far = ETC_DISTANCES[(bits(block, 34, 2) << 1 | bits(block, 32, 1)) as usize];
    [
        shade(first, 0),
        shade(second, far),
        shade(second, 0),
        shade(second, -far),
    ]
}

fn etc_h(block: u64) -> [Texel; 4] {
    let first = [
        bits(block, 59, 4),
        bits(block, 56, 3) << 1 | bits(block, 52, 1),
        bits(block, 51, 1) << 3 | bits(block, 47, 3),
    ];
    let second = [43, 39, 35].map(|at| bits(block, at, 4));
    // The order of the two colours carries the last bit of the distance.
    let far = bits(block, 34, 1) << 2 | bits(block, 32, 1) << 1 | i32::from(first >= second);
    let far = ETC_DISTANCES[far as usize];
    let (first, second) = (first.map(|v| v * 17), second.map(|v| v * 17));
    [
        shade(first, far),
        shade(first, -far),
        shade(second, far),
        shade(second, -far),
    ]
}

fn etc_planar(block: u64) -> [Texel; 16] {
    let six = |v: i32| v << 2 | v >> 4;
    let seven = |v: i32| v << 1 | v >> 6;
    let colour = |r, g, b| [six(r), seven(g), six(b)];
    let origin = colour(
        bits(block, 57, 6),
        bits(block, 56, 1) << 6 | bits(block, 49, 6),
        bits(block, 48, 1) << 5 | bits(block, 43, 2) << 3 | bits(block, 39, 3),
    );
    let across = colour(
        bits(block, 34, 5) << 1 | bits(block, 32, 1),
        bits(block, 25, 7),
        bits(block, 19, 6),
    );
    let down = colour(bits(block, 13, 6), bits(block, 6, 7), bits(block, 0, 6));
    std::array::from_fn(|texel| {
        let (x, y) = ((texel % 4) as i32, (texel / 4) as i32);
        let at = |c: usize| {
            (x * (across[c] - origin[c]) + y * (down[c] - origin[c]) + 4 * origin[c] + 2) >> 2
        };
        shade([at(0), at(1), at(2)], 0)
    })
}

// ---- ASTC ----

/// The colour the format prescribes for a block that breaks its rules.
const ASTC_ERROR: Texel = [255, 0, 255, 255];
/// Most weights in a block, and most endpoint values.
const MAX_WEIGHTS: usize = 64;
const MAX_VALUES: usize = 18;

/// How numbers up to some limit are stored: whole bits, and one trit or quint
/// shared out between several numbers.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Range {
    bits: u32,
    extra: Extra,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Extra {
    None,
    Trit,
    Quint,
}

/// Every range, from two levels to 256.
const RANGES: [Range; 21] = {
    const fn r(bits: u32, extra: Extra) -> Range {
        Range { bits, extra }
    }
    use Extra::{None, Quint, Trit};
    [
        r(1, None),
        r(0, Trit),
        r(2, None),
        r(0, Quint),
        r(1, Trit),
        r(3, None),
        r(1, Quint),
        r(2, Trit),
        r(4, None),
        r(2, Quint),
        r(3, Trit),
        r(5, None),
        r(3, Quint),
        r(4, Trit),
        r(6, None),
        r(4, Quint),
        r(5, Trit),
        r(7, None),
        r(5, Quint),
        r(6, Trit),
        r(8, None),
    ]
};
/// Endpoints with fewer levels than this, six, are not allowed.
const LEAST_COLOUR_RANGE: usize = 4;

impl Range {
    fn stored_bits(self, count: u32) -> u32 {
        count * self.bits
            + match self.extra {
                Extra::None => 0,
                Extra::Trit => (8 * count).div_ceil(5),
                Extra::Quint => (7 * count).div_ceil(3),
            }
    }

    /// Unpacks `out.len()` numbers from the low bits of `data`, handing each to
    /// `finish` as its trit or quint and its plain bits.
    fn unpack(self, data: u128, out: &mut [u8], finish: impl Fn(u32, u32) -> u8) {
        let total = self.stored_bits(out.len() as u32);
        // What follows the numbers belongs to something else, and a cut-off
        // group reads as if zeros followed.
        let mut data = data & (1u128.checked_shl(total).unwrap_or(0).wrapping_sub(1));
        let mut take = |n: u32| {
            let value = data as u32 & ((1 << n) - 1);
            data >>= n;
            value
        };
        // How many bits of the shared value follow each number.
        let shares: &[u32] = match self.extra {
            Extra::None => &[0],
            Extra::Trit => &[2, 2, 1, 2, 1],
            Extra::Quint => &[3, 2, 2],
        };
        for group in out.chunks_mut(shares.len()) {
            let mut low = [0; 5];
            let (mut shared, mut at) = (0, 0);
            for (low, &share) in low.iter_mut().zip(shares) {
                *low = take(self.bits);
                shared |= take(share) << at;
                at += share;
            }
            let high = match self.extra {
                Extra::None => [0; 5],
                Extra::Trit => trits(shared),
                Extra::Quint => quints(shared),
            };
            for ((out, high), low) in group.iter_mut().zip(high).zip(low) {
                *out = finish(high, low);
            }
        }
    }
}

/// Five base-three digits from eight bits.
fn trits(t: u32) -> [u32; 5] {
    let bit = |n: u32| t >> n & 1;
    let (c, t3, t4) = if t >> 2 & 7 == 7 {
        (t >> 5 << 2 | t & 3, 2, 2)
    } else if t >> 5 & 3 == 3 {
        (t & 31, bit(7), 2)
    } else {
        (t & 31, t >> 5 & 3, bit(7))
    };
    let bit = |n: u32| c >> n & 1;
    if c & 3 == 3 {
        [bit(3) << 1 | (bit(2) & !bit(3)), bit(4), 2, t3, t4]
    } else if c >> 2 & 3 == 3 {
        [c & 3, 2, 2, t3, t4]
    } else {
        [bit(1) << 1 | (bit(0) & !bit(1)), c >> 2 & 3, bit(4), t3, t4]
    }
}

/// Three base-five digits from seven bits.
fn quints(q: u32) -> [u32; 5] {
    let bit = |n: u32| q >> n & 1;
    if q >> 1 & 3 == 3 && q >> 5 & 3 == 0 {
        let q2 = bit(0) << 2 | (bit(4) & !bit(0)) << 1 | (bit(3) & !bit(0));
        return [4, 4, q2, 0, 0];
    }
    let (c, q2) = if q >> 1 & 3 == 3 {
        ((q >> 3 & 3) << 3 | (!(q >> 5) & 3) << 1 | bit(0), 4)
    } else {
        (q & 31, q >> 5 & 3)
    };
    if c & 7 == 5 {
        [c >> 3 & 3, 4, q2, 0, 0]
    } else {
        [c & 7, c >> 3 & 3, q2, 0, 0]
    }
}

/// `value`, `from` bits wide, repeated to fill `to` bits.
fn repeat(value: u32, from: u32, to: u32) -> u32 {
    if from == 0 {
        return 0;
    }
    let (mut out, mut have) = (value, from);
    while have < to {
        out = out << from | value;
        have += from;
    }
    out >> (have - to)
}

/// A stored weight as 0 to 64.
fn weight_value(range: Range, high: u32, low: u32) -> u8 {
    let bit = |n: u32| low >> n & 1;
    let value = match (range.extra, range.bits) {
        (Extra::None, bits) => repeat(low, bits, 6),
        (Extra::Trit, 0) => [0, 32, 63][high.min(2) as usize],
        (Extra::Quint, 0) => [0, 16, 32, 47, 63][high.min(4) as usize],
        (extra, bits) => {
            let (scale, spread) = match (extra, bits) {
                (Extra::Trit, 1) => (50, 0),
                (Extra::Trit, 2) => (23, bit(1) * 0b100_0101),
                (Extra::Trit, _) => (11, (low >> 1) * 0b010_0001),
                (_, 1) => (28, 0),
                _ => (13, bit(1) * 0b100_0010),
            };
            let flip = bit(0) * 0x7F;
            flip & 0x20 | ((high * scale + spread) ^ flip) >> 2
        }
    };
    (value + u32::from(value > 32)) as u8
}

/// A stored endpoint value as 0 to 255.
fn colour_value(range: Range, high: u32, low: u32) -> u8 {
    let bit = |n: u32| low >> n & 1;
    let (scale, spread) = match (range.extra, range.bits) {
        (Extra::None, bits) => return repeat(low, bits, 8) as u8,
        (Extra::Trit, 1) => (204, 0),
        (Extra::Trit, 2) => (93, bit(1) * 0b1_0001_0110),
        (Extra::Trit, 3) => (44, (low >> 1) * 0b0_1000_0101),
        (Extra::Trit, 4) => (22, (low >> 1) * 0b0_0100_0001),
        (Extra::Trit, 5) => (11, (low >> 1) << 5 | low >> 3),
        (Extra::Trit, _) => (5, (low >> 1) << 4 | low >> 5),
        (_, 1) => (113, 0),
        (_, 2) => (54, bit(1) * 0b1_0000_1100),
        (_, 3) => (26, (low >> 1) << 7 | (low >> 1) << 1 | low >> 2),
        (_, 4) => (13, (low >> 1) << 6 | low >> 2),
        _ => (6, (low >> 1) << 5 | low >> 4),
    };
    let flip = bit(0) * 0x1FF;
    (flip & 0x80 | ((high * scale + spread) ^ flip) >> 2) as u8
}

/// What the size of the block decides, worked out once.
struct AstcShape {
    width: usize,
    height: usize,
    srgb: bool,
    /// Position of each column and row in 1024ths of the block.
    columns: [usize; 12],
    rows: [usize; 12],
}

impl AstcShape {
    fn new(width: usize, height: usize, srgb: bool) -> Self {
        let places = |side: usize| {
            let step = (1024 + side / 2) / (side - 1).max(1);
            std::array::from_fn(|at| step * at)
        };
        Self {
            width,
            height,
            srgb,
            columns: places(width),
            rows: places(height),
        }
    }
}

/// The grid of weights: its size, range and whether there are two planes.
fn astc_grid(mode: u32) -> Option<(usize, usize, Range, bool)> {
    let two = |at: u32| mode >> at & 3;
    let (a, b) = (two(5), two(7));
    let (mut high, mut dual) = (mode >> 9 & 1, mode >> 10 & 1 == 1);
    let (width, height, level);
    if two(0) != 0 {
        level = two(0) << 1 | mode >> 4 & 1;
        (width, height) = match two(2) {
            0 => (b + 4, a + 2),
            1 => (b + 8, a + 2),
            2 => (a + 2, b + 8),
            _ if b >> 1 == 0 => (a + 2, (b & 1) + 6),
            _ => ((b & 1) + 2, a + 2),
        };
    } else {
        level = two(2) << 1 | mode >> 4 & 1;
        (width, height) = match (b, a) {
            (0, _) => (12, a + 2),
            (1, _) => (a + 2, 12),
            (2, _) => {
                (high, dual) = (0, false);
                (a + 6, two(9) + 6)
            }
            (_, 0) => (6, 10),
            (_, 1) => (10, 6),
            _ => return None,
        };
    }
    // Levels 0 and 1 are reserved; the high set starts at ten levels.
    let range = RANGES.get((level.checked_sub(2)? + high * 6) as usize)?;
    Some((width as usize, height as usize, *range, dual))
}

/// A block of one colour.
fn astc_solid(block: u128, srgb: bool) -> Result<Texel, String> {
    if block >> 9 & 1 == 1 {
        return Err("HDR textures cannot be previewed.".into());
    }
    let place = |at: u32| (block >> at) as u32 & 0x1FFF;
    let [left, right, top, bottom] = [12, 25, 38, 51].map(place);
    let everywhere = [left, right, top, bottom] == [0x1FFF; 4];
    if block >> 10 & 3 != 3 || (!everywhere && (left >= right || top >= bottom)) {
        return Ok(ASTC_ERROR);
    }
    Ok([64, 80, 96, 112].map(|at| narrow((block >> at) as u32 & 0xFFFF, srgb)))
}

/// Sixteen bits as eight.
fn narrow(value: u32, srgb: bool) -> u8 {
    if srgb {
        (value >> 8) as u8
    } else {
        ((value * 255 + 32_767) / 65_535) as u8
    }
}

/// `Err` only for HDR, which has no eight-bit picture; a block that is not
/// valid is drawn in the error colour, as the format asks.
fn astc_texels(
    block: u128,
    shape: &AstcShape,
    out: &mut [Texel; MAX_TEXELS],
) -> Result<(), String> {
    let used = shape.width * shape.height;
    if block & 0x1FF == 0x1FC {
        out[..used].fill(astc_solid(block, shape.srgb)?);
        return Ok(());
    }
    if astc_block(block, shape, out)?.is_none() {
        out[..used].fill(ASTC_ERROR);
    }
    Ok(())
}

fn astc_block(
    block: u128,
    shape: &AstcShape,
    out: &mut [Texel; MAX_TEXELS],
) -> Result<Option<()>, String> {
    let low = |at: u32, n: u32| (block >> at) as u32 & ((1 << n) - 1);
    let Some((across, down, range, dual)) = astc_grid(low(0, 11)) else {
        return Ok(None);
    };
    let planes = 1 + usize::from(dual);
    let count = across * down * planes;
    if across > shape.width || down > shape.height || count > MAX_WEIGHTS {
        return Ok(None);
    }
    let weight_bits = range.stored_bits(count as u32);
    let parts = low(11, 2) as usize + 1;
    if !(24..=96).contains(&weight_bits) || (dual && parts == 4) {
        return Ok(None);
    }

    // Endpoint modes, one shared or one for each partition; the bits that do
    // not fit in front sit just below the weights.
    let mut modes = [0u32; 4];
    let mut below = 128 - weight_bits;
    let start = if parts == 1 {
        modes[0] = low(13, 4);
        17
    } else {
        let packed = low(23, 6);
        if packed & 3 == 0 {
            modes = [packed >> 2; 4];
        } else {
            let more = 3 * parts as u32 - 4;
            below -= more;
            let packed = (packed | low(below, more) << 6) >> 2;
            for (part, mode) in modes.iter_mut().enumerate().take(parts) {
                let class = (low(23, 2) - 1) + (packed >> part & 1);
                *mode = class << 2 | packed >> (parts + part * 2) & 3;
            }
        }
        29
    };
    let modes = &modes[..parts];
    let plane_channel = if dual {
        below -= 2;
        low(below, 2) as usize
    } else {
        4
    };

    let values = modes.iter().map(|mode| ((mode >> 2) + 1) * 2).sum::<u32>();
    if values as usize > MAX_VALUES || below < start {
        return Ok(None);
    }
    let Some(colour) = RANGES
        .iter()
        .skip(LEAST_COLOUR_RANGE)
        .rev()
        .find(|range| range.stored_bits(values) <= below - start)
    else {
        return Ok(None);
    };
    // A mode that is only for HDR has no meaning here.
    if modes
        .iter()
        .any(|mode| matches!(mode, 2 | 3 | 7 | 11 | 14 | 15))
    {
        return Err("HDR textures cannot be previewed.".into());
    }
    let mut stored = [0u8; MAX_VALUES];
    colour.unpack(
        block >> start,
        &mut stored[..values as usize],
        |high, low| colour_value(*colour, high, low),
    );
    let mut ends = [[[0u32; 4]; 2]; 4];
    let mut rest = &stored[..];
    for (pair, &mode) in ends.iter_mut().zip(modes) {
        let (mine, after) = rest.split_at(((mode >> 2) + 1) as usize * 2);
        rest = after;
        let mut v = [0i32; 8];
        for (cell, &value) in v.iter_mut().zip(mine) {
            *cell = value.into();
        }
        *pair = astc_ends(mode, v).map(|end| {
            end.map(|channel| {
                let channel = channel.clamp(0, 255) as u32;
                channel << 8 | if shape.srgb { 0x80 } else { channel }
            })
        });
    }

    // The weights are stored from the top bit down.
    let mut weights = [0u8; MAX_WEIGHTS];
    range.unpack(block.reverse_bits(), &mut weights[..count], |high, low| {
        weight_value(range, high, low)
    });
    let split = (parts > 1).then(|| Partition::new(low(13, 10), parts));
    let small = u32::from(shape.width * shape.height < 31);
    let mut texels = out.iter_mut();
    for y in 0..shape.height {
        let gy = (shape.rows[y] * (down - 1) + 32) >> 6;
        let (row, fy) = (gy >> 4, gy & 15);
        for x in 0..shape.width {
            let gx = (shape.columns[x] * (across - 1) + 32) >> 6;
            let (column, fx) = (gx >> 4, gx & 15);
            let both = (fx * fy + 8) >> 4;
            let corner = row * across + column;
            let weight = |plane: usize| {
                let at = |index: usize| {
                    let stored = weights.get(index * planes + plane);
                    usize::from(stored.copied().unwrap_or(0))
                };
                let sum = at(corner) * (16 + both - fx - fy)
                    + at(corner + 1) * (fx - both)
                    + at(corner + across) * (fy - both)
                    + at(corner + across + 1) * both;
                ((sum + 8) >> 4) as u32
            };
            let part = match &split {
                None => 0,
                Some(split) => split.of((x as u32) << small, (y as u32) << small),
            };
            let [from, to] = &ends[part];
            let first = weight(0);
            let second = if dual { weight(1) } else { first };
            let Some(texel) = texels.next() else { break };
            *texel = std::array::from_fn(|channel| {
                let w = if channel == plane_channel {
                    second
                } else {
                    first
                };
                let mixed = (from[channel] * (64 - w) + to[channel] * w + 32) >> 6;
                narrow(mixed, shape.srgb)
            });
        }
    }
    Ok(Some(()))
}

/// The two colours of a partition, before clamping.
fn astc_ends(mode: u32, v: [i32; 8]) -> [[i32; 4]; 2] {
    // Moves the top bit of the offset into the base and makes it signed.
    let shift = |offset: i32, base: i32| {
        let base = base >> 1 | offset & 0x80;
        let offset = offset >> 1 & 0x3F;
        (
            base,
            base + if offset & 0x20 != 0 {
                offset - 64
            } else {
                offset
            },
        )
    };
    let toward_blue = |[r, g, b, a]: [i32; 4]| [(r + b) >> 1, (g + b) >> 1, b, a];
    match mode {
        0 => [v[0], v[1]].map(|l| [l, l, l, 255]),
        1 => {
            let low = v[0] >> 2 | v[1] & 0xC0;
            [low, low + (v[1] & 0x3F)].map(|l| [l, l, l, 255])
        }
        4 => [[v[0], v[0], v[0], v[2]], [v[1], v[1], v[1], v[3]]],
        5 => {
            let ((l0, l1), (a0, a1)) = (shift(v[1], v[0]), shift(v[3], v[2]));
            [[l0, l0, l0, a0], [l1, l1, l1, a1]]
        }
        6 | 10 => {
            let (a0, a1) = if mode == 10 { (v[4], v[5]) } else { (255, 255) };
            let scaled = |c: i32| (c * v[3]) >> 8;
            [
                [scaled(v[0]), scaled(v[1]), scaled(v[2]), a0],
                [v[0], v[1], v[2], a1],
            ]
        }
        8 | 12 => {
            let (a0, a1) = if mode == 12 { (v[6], v[7]) } else { (255, 255) };
            let (first, second) = ([v[0], v[2], v[4], a0], [v[1], v[3], v[5], a1]);
            if v[1] + v[3] + v[5] >= v[0] + v[2] + v[4] {
                [first, second]
            } else {
                [toward_blue(second), toward_blue(first)]
            }
        }
        _ => {
            let (r, g, b) = (shift(v[1], v[0]), shift(v[3], v[2]), shift(v[5], v[4]));
            let a = if mode == 13 {
                shift(v[7], v[6])
            } else {
                (255, 255)
            };
            let (first, second) = ([r.0, g.0, b.0, a.0], [r.1, g.1, b.1, a.1]);
            if r.1 + g.1 + b.1 >= r.0 + g.0 + b.0 {
                [first, second]
            } else {
                [toward_blue(second), toward_blue(first)]
            }
        }
    }
}

/// The pattern that assigns texels to partitions, seeded once per block.
struct Partition {
    parts: usize,
    /// Slope across, slope down and offset of each partition's plane.
    planes: [[u32; 3]; 4],
}

impl Partition {
    fn new(seed: u32, parts: usize) -> Self {
        let mut n = seed + (parts as u32 - 1) * 1024;
        n ^= n >> 15;
        n = n.wrapping_mul(0xEEDE_0891);
        n ^= n >> 5;
        n = n.wrapping_add(n << 16);
        n ^= n >> 7;
        n ^= n >> 3;
        n ^= n << 6;
        n ^= n >> 17;
        let coarse = if seed & 2 != 0 { 4 } else { 5 };
        let fine = if parts == 3 { 6 } else { 5 };
        let (across, down) = if seed & 1 != 0 {
            (coarse, fine)
        } else {
            (fine, coarse)
        };
        let slope = |at: u32, by: u32| {
            let value = n >> at & 15;
            (value * value) >> by
        };
        Self {
            parts,
            planes: std::array::from_fn(|part| {
                let at = part as u32 * 8;
                let offset = n >> (14 - part as u32 * 4);
                [slope(at, across), slope(at + 4, down), offset]
            }),
        }
    }

    fn of(&self, x: u32, y: u32) -> usize {
        let mut best = (0, 0);
        for (part, [across, down, offset]) in self.planes.iter().enumerate().take(self.parts) {
            let height = (across * x + down * y).wrapping_add(*offset) & 63;
            if part == 0 || height > best.1 {
                best = (part, height);
            }
        }
        best.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn words(fields: &[u32]) -> Vec<u8> {
        fields.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    fn offered(bytes: &[u8]) -> bool {
        let mut reader = Cursor::new(bytes);
        can_decode(&mut Source::new(&mut reader).unwrap(), "")
    }

    fn pixels(bytes: &[u8]) -> Vec<Texel> {
        let picture = decode(bytes, "").unwrap().unwrap();
        assert!(offered(bytes));
        assert_eq!(
            picture.rgba.len(),
            picture.width as usize * picture.height as usize * 4
        );
        picture.rgba.as_chunks::<4>().0.to_vec()
    }

    fn refusal(bytes: &[u8]) -> String {
        assert!(!offered(bytes));
        decode(bytes, "").unwrap().unwrap_err()
    }

    /// A VTF header without its resource list; `header` is its stated size.
    fn vtf(minor: u32, header: usize, format: u32, size: (u16, u16), mips: u8) -> Vec<u8> {
        let mut out = vec![0; header];
        put(&mut out, 0, b"VTF\0");
        put(&mut out, 4, &words(&[7, minor, header as u32]));
        put(&mut out, 16, &size.0.to_le_bytes());
        put(&mut out, 18, &size.1.to_le_bytes());
        put(&mut out, 24, &1u16.to_le_bytes());
        put(&mut out, 52, &format.to_le_bytes());
        out[56] = mips;
        put(&mut out, 57, &u32::MAX.to_le_bytes());
        out
    }

    fn ktx1(gl: (u32, u32, u32), size: (u32, u32), metadata: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = b"\xABKTX 11\xBB\r\n\x1A\n".to_vec();
        out.extend(words(&[0x0403_0201, gl.0, 1, gl.1, gl.2, 0x1908]));
        out.extend(words(&[size.0, size.1, 0, 0, 1, 1, metadata.len() as u32]));
        out.extend(metadata);
        out.extend(words(&[data.len() as u32]));
        out.extend(data);
        out
    }

    fn entry(key: &[u8], value: &[u8]) -> Vec<u8> {
        let mut out = words(&[(key.len() + 1 + value.len()) as u32]);
        out.extend(key);
        out.push(0);
        out.extend(value);
        out.resize(out.len().next_multiple_of(4), 0);
        out
    }

    fn ktx2(
        format: u32,
        size: (u32, u32),
        flags: u8,
        metadata: &[u8],
        data: &[u8],
        zlib: bool,
    ) -> Vec<u8> {
        let mut out = b"\xABKTX 20\xBB\r\n\x1A\n".to_vec();
        let stored = if zlib {
            let mut packer =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            packer.write_all(data).unwrap();
            packer.finish().unwrap()
        } else {
            data.to_vec()
        };
        out.extend(words(&[format, 1, size.0, size.1, 0, 0, 1, 1]));
        out.extend(words(&[if zlib { 3 } else { 0 }]));
        out.extend(words(&[104, 28, 132, metadata.len() as u32, 0, 0, 0, 0]));
        let at = 132 + metadata.len() as u64;
        for value in [at, stored.len() as u64, data.len() as u64] {
            out.extend(value.to_le_bytes());
        }
        out.extend([0; 28]);
        out[104 + 15] = flags;
        out.extend(metadata);
        out.extend(stored);
        out
    }

    fn pvr(format: u64, size: (u32, u32), metadata: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = b"PVR\x03\0\0\0\0".to_vec();
        out.extend(format.to_le_bytes());
        out.extend(words(&[0, 0, size.1, size.0, 1, 1, 1, 1]));
        out.extend(words(&[metadata.len() as u32]));
        out.extend(metadata);
        out.extend(data);
        out
    }

    fn astc(block: (u8, u8), size: (u32, u32), data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x13, 0xAB, 0xA1, 0x5C, block.0, block.1, 1];
        for side in [size.0, size.1, 1] {
            out.extend(&side.to_le_bytes()[..3]);
        }
        out.extend(data);
        out
    }

    #[test]
    fn vtf_pixel_layouts() {
        let cases: [(u32, &[u8], Texel); 14] = [
            (0, &[1, 2, 3, 4], [1, 2, 3, 4]),
            (1, &[4, 3, 2, 1], [1, 2, 3, 4]),
            (2, &[1, 2, 3], [1, 2, 3, 255]),
            (3, &[3, 2, 1], [1, 2, 3, 255]),
            (4, &[0x1F, 0], [255, 0, 0, 255]),
            (5, &[9], [9, 9, 9, 255]),
            (6, &[9, 7], [9, 9, 9, 7]),
            (8, &[7], [0, 0, 0, 7]),
            (12, &[3, 2, 1, 4], [1, 2, 3, 4]),
            (16, &[3, 2, 1, 4], [1, 2, 3, 255]),
            (17, &[0x1F, 0], [0, 0, 255, 255]),
            (18, &[0, 0x7C], [255, 0, 0, 255]),
            (19, &[0x21, 0x43], [51, 34, 17, 68]),
            (21, &[0xE0, 0x83], [0, 255, 0, 255]),
        ];
        for (format, stored, expected) in cases {
            let mut file = vtf(1, 64, format, (1, 1), 1);
            file.extend(stored);
            assert_eq!(pixels(&file), [expected], "format {format}");
        }
        for format in [7, 9, 10, 11, 22, 24, 25, 99] {
            let mut file = vtf(1, 64, format, (1, 1), 1);
            file.extend([0; 16]);
            assert_eq!(refusal(&file), NOT_SHOWN);
        }
    }

    /// The largest mip is last, after a thumbnail and every smaller mip of
    /// every frame.
    #[test]
    fn vtf_finds_the_top_mip() {
        let top = [[1, 2, 3, 4], [5, 6, 7, 8]];
        let mut file = vtf(2, 80, 0, (2, 1), 2);
        put(&mut file, 24, &2u16.to_le_bytes());
        put(&mut file, 57, &13u32.to_le_bytes());
        (file[61], file[62], file[63]) = (4, 4, 1);
        file.extend([0xAA; 8 + 2 * 4]);
        file.extend(top.as_flattened());
        file.extend([0xBB; 8]);
        assert_eq!(pixels(&file), top);
        assert_eq!(refusal(&file[..file.len() - 9]), ENDS_EARLY);

        // From 7.3 a list of resources says where it is.
        let mut file = vtf(4, 96, 0, (2, 1), 1);
        file[68] = 2;
        put(&mut file, 80, &[1, 0, 0, 0, 96, 0, 0, 0, 0x30, 0, 0, 0, 98]);
        file.extend([0xCC; 2]);
        file.extend(top.as_flattened());
        assert_eq!(pixels(&file), top);
        file[88] = 0x31;
        assert!(refusal(&file).contains("holds no picture"));
    }

    #[test]
    fn vtf_cube_maps_prove_their_face_count() {
        for (start, faces) in [(0u16, 7), (0xFFFF, 6)] {
            let mut file = vtf(1, 64, 5, (2, 2), 2);
            put(&mut file, 20, &0x4000u32.to_le_bytes());
            put(&mut file, 26, &start.to_le_bytes());
            file.extend(vec![0xAA; faces]);
            file.extend([1, 2, 3, 4]);
            file.extend(vec![0xBB; 4 * (faces - 1)]);
            let grey: Vec<u8> = pixels(&file).iter().map(|texel| texel[0]).collect();
            assert_eq!(grey, [1, 2, 3, 4]);
            file.push(0);
            assert!(refusal(&file).contains("cube map"));
        }
    }

    /// BC1 without alpha shows black where BC1 with alpha shows nothing.
    #[test]
    fn bc1_fourth_colour() {
        let block = [0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        let one = |gl| pixels(&ktx1((0, 0, gl), (1, 1), &[], &block))[0];
        assert_eq!(one(0x83F0), [0, 0, 0, 255]);
        assert_eq!(one(0x83F1), [0; 4]);
        let mut file = vtf(1, 64, 13, (1, 1), 1);
        file.extend(block);
        assert_eq!(pixels(&file), [[0, 0, 0, 255]]);
        put(&mut file, 20, &0x1000u32.to_le_bytes());
        assert_eq!(pixels(&file), [[0; 4]]);
    }

    #[test]
    fn ktx1_rows_are_padded_and_may_run_upwards() {
        let rgb = (0x1401, 0x1907, 0x8051);
        let data = [1, 2, 3, 0, 4, 5, 6, 0];
        let down = [[1, 2, 3, 255], [4, 5, 6, 255]];
        assert_eq!(pixels(&ktx1(rgb, (1, 2), &[], &data)), down);
        let up = entry(b"KTXorientation", b"S=r,T=u\0");
        let file = ktx1(rgb, (1, 2), &up, &data);
        assert_eq!(pixels(&file), [down[1], down[0]]);
        // Without the padding the rows cannot be told apart.
        assert!(refusal(&ktx1(rgb, (1, 2), &[], &data[..6])).contains("does not match"));
        // The same file written by a big-endian machine.
        let mut big = ktx1(rgb, (1, 2), &[], &data);
        let (sizes, _) = big[12..68].as_chunks_mut::<4>();
        sizes.iter_mut().for_each(|word| word.reverse());
        assert_eq!(pixels(&big), down);
        // Signed, integer, float and packed pixels.
        for gl in [
            (0x1400, 0x1908, 0x8F97),
            (0x1401, 0x8D99, 0x8D7C),
            (0x140B, 0x1908, 0x881A),
            (0x8363, 0x1907, 0x8D62),
            (0, 0, 0x8C02),
            (0, 0, 0x8E8F),
        ] {
            assert_eq!(refusal(&ktx1(gl, (1, 1), &[], &[0; 8])), NOT_SHOWN);
        }
    }

    #[test]
    fn ktx2_levels_and_metadata() {
        let data = [10, 20, 30, 40, 50, 60, 70, 80];
        for zlib in [false, true] {
            let file = ktx2(37, (2, 1), 0, &[], &data, zlib);
            assert_eq!(pixels(&file).as_flattened(), data);
        }
        let flipped = entry(b"KTXorientation", b"lu\0");
        let file = ktx2(37, (2, 1), 0, &flipped, &data, false);
        assert_eq!(pixels(&file), [[50, 60, 70, 80], [10, 20, 30, 40]]);
        let file = ktx2(37, (1, 1), 1, &[], &[50, 100, 0, 100], false);
        assert_eq!(pixels(&file), [[128, 255, 0, 100]]);
        let swizzle = entry(b"KTXswizzle", b"rrrg\0");
        let file = ktx2(16, (1, 1), 0, &swizzle, &[7, 9], true);
        assert_eq!(pixels(&file), [[7, 7, 7, 9]]);
        // One channel is grey unless the file says what it is.
        assert_eq!(
            pixels(&ktx2(9, (1, 1), 0, &[], &[7], false)),
            [[7, 7, 7, 255]]
        );
        let swizzle = entry(b"KTXswizzle", b"rg01\0");
        assert_eq!(
            pixels(&ktx2(9, (1, 1), 0, &swizzle, &[7], false)),
            [[7, 0, 0, 255]]
        );
        for scheme in [1, 2, 4] {
            let mut file = ktx2(37, (2, 1), 0, &[], &data, false);
            file[44] = scheme;
            assert!(refusal(&file).contains("compression"));
        }
        assert_eq!(
            refusal(&ktx2(0, (4, 4), 0, &[], &[0; 16], false)),
            NOT_SHOWN
        );
        // A stream that is cut short, or fails its checksum.
        let mut file = ktx2(37, (2, 1), 0, &[], &data, true);
        *file.last_mut().unwrap() ^= 1;
        assert!(decode(&file, "").unwrap().is_err());
        let file = ktx2(37, (2, 1), 0, &[], &data[..4], true);
        assert!(refusal(&file).contains("does not match"));
    }

    #[test]
    fn pvr_layouts_and_orientation() {
        let layout = |letters: &[u8; 4], bits: [u8; 4]| {
            u64::from(u32::from_le_bytes(*letters)) | u64::from(u32::from_le_bytes(bits)) << 32
        };
        let bgra = layout(b"bgra", [8; 4]);
        assert_eq!(
            pixels(&pvr(bgra, (1, 1), &[], &[3, 2, 1, 4])),
            [[1, 2, 3, 4]]
        );
        let grey = layout(b"la\0\0", [8, 8, 0, 0]);
        assert_eq!(pixels(&pvr(grey, (1, 1), &[], &[3, 4])), [[3, 3, 3, 4]]);
        let red = layout(b"r\0\0\0", [8, 0, 0, 0]);
        let mut up = b"PVR\x03".to_vec();
        up.extend(words(&[3, 3]));
        up.extend([0, 1, 0]);
        let file = pvr(red, (1, 2), &up, &[1, 2]);
        assert_eq!(pixels(&file), [[2, 2, 2, 255], [1, 1, 1, 255]]);
        let packed = layout(b"rgb\0", [5, 6, 5, 0]);
        for format in [0, 1, 2, 3, 4, 5, 14, 41, packed] {
            assert_eq!(refusal(&pvr(format, (8, 8), &[], &[0; 512])), NOT_SHOWN);
        }
        let mut signed = pvr(bgra, (1, 1), &[], &[0; 4]);
        signed[20] = 1;
        assert_eq!(refusal(&signed), NOT_SHOWN);
    }

    #[test]
    fn etc_blocks_by_hand() {
        // Individual mode: 0x8 and 0x4 as the two halves, step +2 on every
        // texel but the first, which is +8.
        let block = 0x8484_8400_0000_0001u64;
        let file = ktx1((0, 0, 0x8D64), (4, 1), &[], &block.to_be_bytes());
        let grey = |v| [v, v, v, 255];
        assert_eq!(pixels(&file), [grey(144), grey(138), grey(70), grey(70)]);
        // EAC: base 128, scale 1, table 13, every index 4, whose step is zero.
        let mut data = 0x801D_9249_2492_4924u64.to_be_bytes().to_vec();
        data.extend(block.to_be_bytes());
        let file = ktx1((0, 0, 0x9278), (1, 1), &[], &data);
        assert_eq!(pixels(&file), [[144, 144, 144, 128]]);
    }

    #[test]
    fn astc_solid_blocks() {
        let solid = |low: u64, colour: [u16; 4]| {
            let mut block = low.to_le_bytes().to_vec();
            block.extend(colour.iter().flat_map(|c| c.to_le_bytes()));
            block
        };
        let colour = [0xFFFF, 0x8080, 0, 0x4040];
        let block = solid(0xFFFF_FFFF_FFFF_FDFC, colour);
        let file = astc((6, 5), (2, 1), &block);
        assert_eq!(pixels(&file), [[255, 128, 0, 64]; 2]);
        // Extent coordinates that run backwards break the rules.
        let file = astc((4, 4), (1, 1), &solid(0xDFC, colour));
        assert_eq!(pixels(&file), [ASTC_ERROR]);
        let hdr = solid(0xFFFF_FFFF_FFFF_FFFC, colour);
        let file = astc((4, 4), (1, 1), &hdr);
        assert!(offered(&file));
        assert!(decode(&file, "").unwrap().unwrap_err().contains("HDR"));
        for bad in [(3, 4), (4, 5), (0, 0), (12, 8)] {
            assert_eq!(refusal(&astc(bad, (1, 1), &[0; 16])), DAMAGED);
        }
        let mut volume = astc((4, 4), (1, 1), &[0; 16]);
        volume[13] = 2;
        assert!(refusal(&volume).contains("Three-dimensional"));
    }

    fn noise(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn crc(rgba: &[u8]) -> u32 {
        let mut crc = flate2::Crc::new();
        crc.update(rgba);
        crc.sum()
    }

    /// The same random blocks went through SwiftShader's decoders, by way of
    /// WebGL: ETC2 came out identical, EAC R and RG within one step of
    /// rounding eleven bits to eight.
    #[test]
    fn etc_matches_a_reference_decoder() {
        for (internal, words, expected) in ETC_CRCS {
            let mut state = 0x9E37_79B9_7F4A_7C15;
            let data: Vec<u8> = (0..1024 * words)
                .flat_map(|_| noise(&mut state).to_be_bytes())
                .collect();
            let file = ktx1((0, 0, internal), (128, 128), &[], &data);
            let picture = decode(&file, "").unwrap().unwrap();
            assert_eq!(crc(&picture.rgba), expected, "0x{internal:X}");
        }
    }

    /// Every size of block, checked the same way. SwiftShader goes through a
    /// half float, which costs it up to one step; with the same detour the two
    /// are identical.
    #[test]
    fn astc_matches_a_reference_decoder() {
        for ((width, height), expected) in ASTC_SIZES.into_iter().zip(ASTC_CRCS) {
            let shape = AstcShape::new(width as usize, height as usize, false);
            let mut state = 0x9E37_79B9_7F4A_7C15;
            let mut data = Vec::new();
            while data.len() < 1600 * 16 {
                let block = u128::from(noise(&mut state)) << 64 | u128::from(noise(&mut state));
                // Blocks for HDR are refused.
                if astc_texels(block, &shape, &mut [[0; 4]; MAX_TEXELS]).is_ok() {
                    data.extend(block.to_le_bytes());
                }
            }
            let size = (width * 40, height * 40);
            let picture = decode(&astc((width as u8, height as u8), size, &data), "");
            let sum = crc(&picture.unwrap().unwrap().rgba);
            assert_eq!(sum, expected, "{width} x {height}");
        }
    }

    #[test]
    fn size_is_refused_before_allocating() {
        for size in [(8193, 1), (1, 60_000), (8192, 2049), (0, 4)] {
            let file = ktx1((0, 0, 0x8D64), size, &[], &[0; 64]);
            assert!(!offered(&file));
            assert!(decode(&file, "").unwrap().is_err());
            assert!(!offered(&pvr(6, size, &[], &[0; 64])));
            assert!(!offered(&astc((4, 4), size, &[0; 64])));
            assert!(!offered(&ktx2(37, size, 0, &[], &[0; 64], true)));
        }
        // A short stream that claims a large picture gives only what it holds.
        let mut file = ktx2(37, (4096, 4096), 0, &[], &[0; 64], true);
        put(&mut file, 96, &(4096u64 * 4096 * 4).to_le_bytes());
        assert!(offered(&file));
        assert_eq!(decode(&file, "").unwrap().unwrap_err(), ENDS_EARLY);
    }

    #[test]
    fn other_files_are_not_claimed() {
        for bytes in [&b""[..], b"VTF", b"DDS \x7C\0\0\0", &[0; 200]] {
            assert!(decode(bytes, "vtf").is_none());
            assert!(!offered(bytes));
        }
    }

    #[test]
    fn damaged_files_do_not_panic() {
        let mut old = vtf(2, 80, 13, (8, 8), 4);
        put(&mut old, 57, &13u32.to_le_bytes());
        (old[61], old[62], old[63]) = (4, 4, 1);
        old.extend([0x5A; 8 + 3 * 8 + 32]);
        let mut new = vtf(5, 88, 19, (3, 3), 1);
        new[68] = 1;
        put(&mut new, 80, &[0x30, 0, 0, 0, 88]);
        new.extend([0x5A; 18]);
        let mut up = b"PVR\x03".to_vec();
        up.extend(words(&[3, 3, 0]));
        let mut state = 1;
        let blocks: Vec<u8> = (0..8)
            .flat_map(|_| noise(&mut state).to_le_bytes())
            .collect();
        let mut metadata = entry(b"KTXorientation", b"ru\0");
        metadata.extend(entry(b"KTXswizzle", b"bgra\0"));
        let files = [
            old,
            new,
            ktx1((0, 0, 0x9278), (5, 5), &metadata, &blocks),
            ktx1((0x1401, 0x1907, 0x8051), (3, 3), &metadata, &[7; 36]),
            ktx2(157, (5, 5), 1, &metadata, &blocks, true),
            ktx2(149, (5, 5), 1, &metadata, &blocks[..32], false),
            pvr(25, (5, 5), &up, &blocks[..32]),
            astc((4, 4), (5, 5), &blocks),
        ];
        let check = |bytes: &[u8]| {
            let decoded = decode(bytes, "");
            assert!(offered(bytes) || !matches!(decoded, Some(Ok(_))));
        };
        for file in files {
            assert!(offered(&file));
            for end in 0..file.len() {
                check(&file[..end]);
            }
            for _ in 0..600 {
                let mut bad = file.clone();
                for _ in 0..1 + noise(&mut state) % 3 {
                    let at = noise(&mut state) as usize % bad.len();
                    bad[at] = (noise(&mut state) >> 24) as u8;
                }
                check(&bad);
            }
        }
    }

    const ETC_CRCS: [(u32, usize, u32); 5] = [
        (0x9274, 1, 0x0e28_0a93),
        (0x9276, 1, 0x9b69_336e),
        (0x9278, 2, 0xca0c_4d93),
        (0x9270, 1, 0x6fdd_0e81),
        (0x9272, 2, 0xe3b7_5d6f),
    ];
    const ASTC_CRCS: [u32; 14] = [
        0x8558_571f,
        0x6a88_37f8,
        0xfbb1_d6f7,
        0x952b_73d4,
        0x45d8_5344,
        0x5827_7464,
        0x26a4_64c8,
        0x2303_7a09,
        0xc5a7_28d7,
        0x2b4c_9704,
        0x521e_4163,
        0x6191_e600,
        0x92ed_f4d5,
        0xa1c6_8236,
    ];
}
