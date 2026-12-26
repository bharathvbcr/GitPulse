// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sprites that carry their own colours: Aseprite files and Half-Life sprites.
//!
//! [`probe`] reads the structure through a [`Source`] and is the only place
//! that says whether a file can be decoded; [`can_decode`] and [`decode`] both
//! ask it. What comes out is the first frame, composited.
//!
//! Doom pictures and Quake sprites are left alone: their palette is in another
//! file, and a guessed one would show the wrong colours.

use super::texture::{check_size, Decoded, ENDS_EARLY};
use super::{field, AssetInspection, AssetKind, Source};
use std::io::{Cursor, Read};

const DAMAGED: &str = "The sprite file is damaged.";
const NO_COLOUR: &str = "The picture uses a colour its palette does not have.";
/// Most chunks walked in the first frame.
const MAX_CHUNKS: u32 = 4096;
/// Most cel pixels composited for one picture: four full canvases.
const MAX_CEL_PIXELS: u64 = 4 * 16_777_216;

type Texel = [u8; 4];

/// Names the Half-Life and Quake sprites; Aseprite files are named by `game`.
pub(super) fn inspect(src: &mut Source, _ext: &str) -> Option<AssetInspection> {
    let head = src.head();
    let (format, at) = match (head.get(..4)?, field::u32le(head, 4)?) {
        (b"IDSP", 1) => ("Quake sprite", 16),
        (b"IDSP", 2) => ("Half-Life sprite", 20),
        _ => return None,
    };
    let word = |at| field::u32le(head, at);
    let (width, height, frames) = (word(at)?, word(at + 4)?, word(at + 8)?);
    let mut info = AssetInspection::new(AssetKind::Game, format, "application/x-sprite");
    info.fact("Dimensions", format!("{width} × {height}"));
    info.fact("Frames", frames.to_string());
    Some(info)
}

pub(super) fn can_decode(src: &mut Source, _ext: &str) -> bool {
    matches!(probe(src), Some(Ok(_)))
}

/// `None` when the file is not one of these sprites.
pub(super) fn decode(bytes: &[u8], _ext: &str) -> Option<Result<Decoded, String>> {
    let mut reader = Cursor::new(bytes);
    let plan = probe(&mut Source::new(&mut reader).ok()?)?;
    Some(plan.and_then(|plan| run(bytes, &plan)))
}

#[derive(Debug, PartialEq, Eq)]
struct Plan {
    width: u32,
    height: u32,
    pixel: Pixel,
    palette: Vec<Texel>,
    /// Back to front.
    cels: Vec<Cel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pixel {
    Rgba,
    /// Brightness, then alpha.
    Grey,
    /// The index that shows nothing, except on a background layer.
    Indexed {
        clear: Option<u8>,
    },
}

impl Pixel {
    fn bytes(self) -> u64 {
        match self {
            Self::Rgba => 4,
            Self::Grey => 2,
            Self::Indexed { .. } => 1,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Cel {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    opacity: u8,
    background: bool,
    /// Where the pixels are in the file, and the bytes they take there.
    at: u64,
    len: u64,
    zlib: bool,
}

fn probe(src: &mut Source) -> Option<Result<Plan, String>> {
    let head = src.head().to_vec();
    if field::u16le(&head, 4) == Some(0xA5E0) && field::u16le(&head, 132) == Some(0xF1FA) {
        return Some(probe_aseprite(&head, src));
    }
    if head.starts_with(b"IDSP") && field::u32le(&head, 4) == Some(2) {
        return Some(probe_half_life(&head, src));
    }
    None
}

// ---- Aseprite ----

struct Layer {
    shown: bool,
    background: bool,
    tiles: bool,
    normal: bool,
    opacity: u8,
}

/// The layers read so far, and whether each open group is shown.
#[derive(Default)]
struct Layers {
    all: Vec<Layer>,
    open: Vec<bool>,
}

impl Layers {
    /// `flags` are the ones in the file header.
    fn add(&mut self, raw: &[u8], flags: u32) -> Result<(), String> {
        const OPACITY_IS_SET: u32 = 1;
        const GROUPS_BLEND: u32 = 2;
        let short = |at| field::u16le(raw, at).ok_or(DAMAGED);
        let (own, kind, level, blend) = (short(0)?, short(2)?, short(4)?, short(10)?);
        let level = usize::from(level);
        let opacity = *raw.get(12).ok_or(DAMAGED)?;
        if level > self.open.len() {
            return Err(DAMAGED.into());
        }
        self.open.truncate(level);
        let parents = self.open.last().copied().unwrap_or(true);
        // Reference layers are a drawing aid and are never exported.
        let shown = parents && own & 1 != 0 && own & 64 == 0;
        let group = kind == 1;
        if group {
            self.open.push(shown);
        }
        if flags & GROUPS_BLEND != 0 && shown && group && (blend != 0 || opacity != 255) {
            return Err("Sprites with blended layer groups cannot be previewed.".into());
        }
        self.all.push(Layer {
            shown: shown && !group,
            background: own & 8 != 0,
            tiles: kind == 2,
            normal: blend == 0,
            opacity: if flags & OPACITY_IS_SET != 0 {
                opacity
            } else {
                255
            },
        });
        Ok(())
    }
}

fn probe_aseprite(head: &[u8], src: &mut Source) -> Result<Plan, String> {
    let short = |at| field::u16le(head, at).ok_or(DAMAGED);
    let word = |at| field::u32le(head, at).ok_or(DAMAGED);
    let (width, height) = (short(8)?.into(), short(10)?.into());
    let flags = word(14)?;
    let clear = head.get(28).copied();
    let pixel = match short(12)? {
        32 => Pixel::Rgba,
        16 => Pixel::Grey,
        8 => Pixel::Indexed { clear },
        _ => return Err(DAMAGED.into()),
    };
    check_size(width, height)?;
    let end = 128 + u64::from(word(128)?);
    let chunks = match word(140)? {
        0 => u32::from(short(134)?),
        n => n,
    };
    if end > src.len() {
        return Err(ENDS_EARLY.into());
    }
    if chunks > MAX_CHUNKS {
        return Err("The sprite has too many parts to preview.".into());
    }
    let mut layers = Layers::default();
    let (mut palette, mut old_palette) = (Vec::new(), Vec::new());
    let mut new_palette = false;
    let mut cels = Vec::new();
    let mut pixels = 0u64;
    let mut at = 144u64;
    for _ in 0..chunks {
        let start = src.read_at(at, 6).ok_or(DAMAGED)?;
        let size = u64::from(field::u32le(&start, 0).ok_or(DAMAGED)?);
        let next = at + size;
        if size < 6 || next > end {
            return Err(DAMAGED.into());
        }
        let (body, len) = (at + 6, size - 6);
        // Enough for 256 colours whose names run to 250 bytes each.
        let most = |most: u64| len.min(most) as usize;
        match field::u16le(&start, 4) {
            Some(0x2004) => {
                let raw = src.read_at(body, most(13)).ok_or(DAMAGED)?;
                layers.add(&raw, flags)?;
            }
            Some(0x2005) => {
                let raw = src.read_at(body, most(20)).ok_or(DAMAGED)?;
                let layer = field::u16le(&raw, 0).ok_or(DAMAGED)?;
                let shown = layers.all.get(usize::from(layer)).ok_or(DAMAGED)?;
                if let Some(cel) = cel(&raw, shown, pixel, body, len)? {
                    pixels += u64::from(cel.width) * u64::from(cel.height);
                    if pixels > MAX_CEL_PIXELS {
                        return Err("The sprite is too large to preview.".into());
                    }
                    let lift = i32::from(field::u16le(&raw, 9).ok_or(DAMAGED)? as i16);
                    cels.push((i32::from(layer) + lift, lift, cel));
                }
            }
            Some(0x2019) => {
                let raw = src.read_at(body, most(65_536)).ok_or(DAMAGED)?;
                read_palette(&raw, &mut palette)?;
                new_palette = true;
            }
            Some(kind @ (0x0004 | 0x0011)) if !new_palette => {
                let raw = src.read_at(body, most(65_536)).ok_or(DAMAGED)?;
                read_old_palette(&raw, kind == 0x0011, &mut old_palette)?;
            }
            _ => {}
        }
        at = next;
    }
    // The file writes cels by layer; a cel may ask to be lifted past others.
    cels.sort_by_key(|&(order, lift, _)| (order, lift));
    Ok(Plan {
        width,
        height,
        pixel,
        palette: if new_palette { palette } else { old_palette },
        cels: cels.into_iter().map(|(_, _, cel)| cel).collect(),
    })
}

/// `None` for a cel that shows nothing.
fn cel(
    raw: &[u8],
    layer: &Layer,
    pixel: Pixel,
    body: u64,
    len: u64,
) -> Result<Option<Cel>, String> {
    if !layer.shown {
        return Ok(None);
    }
    let short = |at| field::u16le(raw, at).ok_or(DAMAGED);
    let kind = short(7)?;
    if kind == 3 || layer.tiles {
        return Err("Sprites with tilemap layers cannot be previewed.".into());
    }
    if !layer.normal {
        return Err("Sprites with blended layers cannot be previewed.".into());
    }
    if !matches!(kind, 0 | 2) {
        // A link points at an earlier frame, and the first has none.
        return Err(DAMAGED.into());
    }
    let (width, height) = (u32::from(short(16)?), u32::from(short(18)?));
    let len = len.checked_sub(20).ok_or(DAMAGED)?;
    let zlib = kind == 2;
    if !zlib && u64::from(width) * u64::from(height) * pixel.bytes() > len {
        return Err(ENDS_EARLY.into());
    }
    let opacity = scale(*raw.get(6).ok_or(DAMAGED)?, layer.opacity);
    Ok((opacity > 0 && width > 0 && height > 0).then_some(Cel {
        x: i32::from(short(2)? as i16),
        y: i32::from(short(4)? as i16),
        width,
        height,
        opacity,
        background: layer.background,
        at: body + 20,
        len,
        zlib,
    }))
}

fn set(palette: &mut Vec<Texel>, index: usize, colour: Texel) {
    // An index is one byte, so later entries can never be used.
    if index < 256 {
        if palette.len() <= index {
            palette.resize(index + 1, [0, 0, 0, 255]);
        }
        palette[index] = colour;
    }
}

fn read_palette(raw: &[u8], palette: &mut Vec<Texel>) -> Result<(), String> {
    let word = |at| field::u32le(raw, at).ok_or(DAMAGED);
    let (first, last) = (word(4)?, word(8)?);
    let mut at = 20;
    for index in first..=last.min(255) {
        let flags = field::u16le(raw, at).ok_or(DAMAGED)?;
        let colour = raw.get(at + 2..).and_then(<[u8]>::first_chunk);
        set(palette, index as usize, *colour.ok_or(DAMAGED)?);
        at += 6;
        if flags & 1 != 0 {
            at += 2 + usize::from(field::u16le(raw, at).ok_or(DAMAGED)?);
        }
    }
    Ok(())
}

/// Runs of colours, six bits a channel in the oldest files.
fn read_old_palette(raw: &[u8], six: bool, palette: &mut Vec<Texel>) -> Result<(), String> {
    let packets = field::u16le(raw, 0).ok_or(DAMAGED)?;
    let (mut at, mut index) = (2, 0usize);
    for _ in 0..packets {
        let &[skip, count] = raw.get(at..at + 2).ok_or(DAMAGED)? else {
            return Err(DAMAGED.into());
        };
        at += 2;
        index += usize::from(skip);
        let count = if count == 0 { 256 } else { usize::from(count) };
        for &[r, g, b] in raw
            .get(at..at + count * 3)
            .ok_or(DAMAGED)?
            .as_chunks::<3>()
            .0
        {
            let wide = |v: u8| if six { v << 2 | v >> 4 & 3 } else { v };
            set(palette, index, [wide(r), wide(g), wide(b), 255]);
            index += 1;
        }
        at += count * 3;
    }
    Ok(())
}

// ---- Half-Life sprites ----

fn probe_half_life(head: &[u8], src: &Source) -> Result<Plan, String> {
    const HEADER: usize = 40;
    let word = |at| field::u32le(head, at).ok_or(DAMAGED);
    let format = word(12)?;
    if format > 3 || word(28)? == 0 {
        return Err(DAMAGED.into());
    }
    let colours = usize::from(field::u16le(head, HEADER).ok_or(DAMAGED)?);
    if colours == 0 || colours > 256 {
        return Err(DAMAGED.into());
    }
    let start = HEADER + 2;
    let frame = start + colours * 3;
    let raw = head.get(start..frame).ok_or(DAMAGED)?;
    let mut palette: Vec<Texel> = raw
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, g, b]| [r, g, b, 255])
        .collect();
    if format == 2 {
        // The last colour throughout, as opaque as the index is high.
        let &[r, g, b, _] = palette.get(255).ok_or(DAMAGED)?;
        palette = (0..=255).map(|a| [r, g, b, a]).collect();
    }
    if word(frame)? != 0 {
        return Err("Sprites whose first frame is a group cannot be previewed.".into());
    }
    let (width, height) = (word(frame + 12)?, word(frame + 16)?);
    check_size(width, height)?;
    let (at, len) = (frame as u64 + 20, u64::from(width) * u64::from(height));
    if at + len > src.len() {
        return Err(ENDS_EARLY.into());
    }
    Ok(Plan {
        width,
        height,
        pixel: Pixel::Indexed {
            clear: (format == 3).then_some(255),
        },
        palette,
        cels: vec![Cel {
            x: 0,
            y: 0,
            width,
            height,
            opacity: 255,
            background: false,
            at,
            len,
            zlib: false,
        }],
    })
}

// ---- Compositing ----

fn run(bytes: &[u8], plan: &Plan) -> Result<Decoded, String> {
    let (width, height) = (plan.width as usize, plan.height as usize);
    // The size has passed `check_size`.
    let mut rgba = vec![0u8; width * height * 4];
    let pixels = rgba.as_chunks_mut::<4>().0;
    for cel in &plan.cels {
        let from = usize::try_from(cel.at).map_err(|_| ENDS_EARLY)?;
        let len = usize::try_from(cel.len).map_err(|_| ENDS_EARLY)?;
        let stored = from
            .checked_add(len)
            .and_then(|end| bytes.get(from..end))
            .ok_or(ENDS_EARLY)?;
        if cel.zlib {
            draw(flate2::read::ZlibDecoder::new(stored), cel, plan, pixels)?;
        } else {
            draw(stored, cel, plan, pixels)?;
        }
    }
    Ok(Decoded {
        width: plan.width,
        height: plan.height,
        rgba,
    })
}

/// Draws one cel, reading a row at a time so that a cel far larger than the
/// canvas costs no memory.
fn draw(mut stored: impl Read, cel: &Cel, plan: &Plan, pixels: &mut [Texel]) -> Result<(), String> {
    let size = plan.pixel.bytes() as usize;
    let mut row = vec![0u8; cel.width as usize * size];
    let clear = match plan.pixel {
        Pixel::Indexed { clear } if !cel.background => clear,
        _ => None,
    };
    let width = plan.width as usize;
    // Columns of the cel that land on the canvas, and where the first goes.
    let skip = usize::try_from(-cel.x).unwrap_or(0);
    let left = usize::try_from(cel.x).unwrap_or(0);
    for y in 0..cel.height as i32 {
        stored
            .read_exact(&mut row)
            .map_err(|_| "The sprite's picture data is damaged.")?;
        let Ok(y) = usize::try_from(cel.y + y) else {
            continue;
        };
        if y >= plan.height as usize || left >= width {
            // The rest is off the canvas.
            break;
        }
        let Some(line) = pixels.get_mut(y * width + left..(y + 1) * width) else {
            break;
        };
        for (cell, raw) in line.iter_mut().zip(row.chunks_exact(size).skip(skip)) {
            let colour = match (plan.pixel, raw) {
                (Pixel::Rgba, &[r, g, b, a]) => [r, g, b, a],
                (Pixel::Grey, &[v, a]) => [v, v, v, a],
                (_, &[index, ..]) => {
                    if clear == Some(index) {
                        continue;
                    }
                    *plan.palette.get(usize::from(index)).ok_or(NO_COLOUR)?
                }
                _ => return Err(DAMAGED.into()),
            };
            *cell = over(*cell, colour, cel.opacity);
        }
    }
    Ok(())
}

/// `a` times `b`, where 255 stands for one.
fn scale(a: u8, b: u8) -> u8 {
    let t = u32::from(a) * u32::from(b) + 0x80;
    (((t >> 8) + t) >> 8) as u8
}

/// Normal blending with straight alpha, rounded the way Aseprite rounds it.
fn over(back: Texel, front: Texel, opacity: u8) -> Texel {
    let [r, g, b, a] = front;
    let alpha = scale(a, opacity);
    if back[3] == 0 {
        return if alpha == 0 { back } else { [r, g, b, alpha] };
    }
    if alpha == 0 {
        return back;
    }
    let (above, below) = (i32::from(alpha), i32::from(back[3]));
    let total = above + below - i32::from(scale(alpha, back[3]));
    let mix = |back: u8, front: u8| {
        let (back, front) = (i32::from(back), i32::from(front));
        (back + (front - back) * above / total) as u8
    };
    [
        mix(back[0], r),
        mix(back[1], g),
        mix(back[2], b),
        total as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn offered(bytes: &[u8]) -> bool {
        let mut reader = Cursor::new(bytes);
        can_decode(&mut Source::new(&mut reader).unwrap(), "")
    }

    fn pixels(bytes: &[u8]) -> Vec<Texel> {
        let picture = decode(bytes, "").unwrap().unwrap();
        assert!(offered(bytes));
        picture.rgba.as_chunks::<4>().0.to_vec()
    }

    fn refusal(bytes: &[u8]) -> String {
        assert!(!offered(bytes));
        decode(bytes, "").unwrap().unwrap_err()
    }

    fn shorts(values: &[i32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|&value| (value as u16).to_le_bytes())
            .collect()
    }

    fn chunk(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32 + 6).to_le_bytes().to_vec();
        out.extend(kind.to_le_bytes());
        out.extend(body);
        out
    }

    /// One frame; the header says that layer opacity counts and that index 0
    /// is transparent.
    fn ase(depth: u16, size: (u16, u16), chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0; 144];
        let fields: [(usize, u16); 9] = [
            (4, 0xA5E0),
            (6, 1),
            (8, size.0),
            (10, size.1),
            (12, depth),
            (14, 1),
            (132, 0xF1FA),
            (134, chunks.len() as u16),
            (140, chunks.len() as u16),
        ];
        for (at, value) in fields {
            out[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        out.extend(chunks.concat());
        let whole = out.len() as u32;
        out[..4].copy_from_slice(&whole.to_le_bytes());
        out[128..132].copy_from_slice(&(whole - 128).to_le_bytes());
        out
    }

    /// `kind` is 0 for pixels, 1 for a group and 2 for tiles.
    fn layer(flags: i32, kind: i32, level: i32, blend: i32, opacity: u8) -> Vec<u8> {
        let mut body = shorts(&[flags, kind, level, 0, 0, blend]);
        body.extend([opacity, 0, 0, 0, 1, 0, b'L']);
        chunk(0x2004, &body)
    }

    struct TestCel<'a> {
        layer: i32,
        at: (i32, i32),
        opacity: u8,
        lift: i32,
        size: (i32, i32),
        data: &'a [u8],
    }

    impl TestCel<'_> {
        fn new(layer: i32, size: (i32, i32), data: &[u8]) -> TestCel<'_> {
            TestCel {
                layer,
                at: (0, 0),
                opacity: 255,
                lift: 0,
                size,
                data,
            }
        }

        fn write(&self, kind: i32) -> Vec<u8> {
            let mut body = shorts(&[self.layer, self.at.0, self.at.1]);
            body.push(self.opacity);
            body.extend(shorts(&[kind, self.lift]));
            body.extend([0; 5]);
            body.extend(shorts(&[self.size.0, self.size.1]));
            if kind == 2 {
                let mut packer =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
                packer.write_all(self.data).unwrap();
                body.extend(packer.finish().unwrap());
            } else {
                body.extend(self.data);
            }
            chunk(0x2005, &body)
        }
    }

    const RED: Texel = [255, 0, 0, 255];
    const BLUE: Texel = [0, 0, 255, 255];
    const NONE: Texel = [0; 4];

    #[test]
    fn cels_raw_and_compressed_are_placed_and_cropped() {
        for kind in [0, 2] {
            let data = [RED, BLUE, [1, 2, 3, 4], RED].concat();
            let mut cel = TestCel::new(0, (2, 2), &data);
            let draw = |cel: &TestCel| {
                pixels(&ase(32, (2, 2), &[layer(1, 0, 0, 0, 255), cel.write(kind)]))
            };
            assert_eq!(draw(&cel).concat(), data);
            cel.at = (1, 1);
            assert_eq!(draw(&cel), [NONE, NONE, NONE, RED]);
            cel.at = (-1, -1);
            assert_eq!(draw(&cel), [RED, NONE, NONE, NONE]);
            for at in [(2, 0), (0, 2), (-2, 0), (0, -2), (-32768, 32767)] {
                cel.at = at;
                assert_eq!(draw(&cel), [NONE; 4]);
            }
        }
    }

    #[test]
    fn layers_blend_with_their_opacity() {
        let half = [0, 0, 255, 128];
        let draw = |chunks: &[Vec<u8>]| pixels(&ase(32, (1, 1), chunks))[0];
        let mut over = TestCel::new(1, (1, 1), &half);
        let under = TestCel::new(0, (1, 1), &RED).write(0);
        let layers = [layer(1, 0, 0, 0, 255), layer(1, 0, 0, 0, 255)].concat();
        let pair = |layers: &[u8], over: &TestCel| {
            // Two layer chunks end to end, split again for the count.
            let (a, b) = layers.split_at(layers.len() / 2);
            draw(&[a.to_vec(), b.to_vec(), under.clone(), over.write(2)])
        };
        // 255 + (0 - 255) * 128 / 255, and the other way round.
        assert_eq!(pair(&layers, &over), [127, 0, 128, 255]);
        over.opacity = 128;
        // 128 of 255 of 128 is 64.
        assert_eq!(pair(&layers, &over), [191, 0, 64, 255]);
        let faint = [layer(1, 0, 0, 0, 255), layer(1, 0, 0, 0, 128)].concat();
        assert_eq!(pair(&faint, &over), [223, 0, 32, 255]);
        over.opacity = 0;
        assert_eq!(pair(&layers, &over), RED);

        // On nothing, the colour is kept and only its alpha is scaled.
        let mut cel = TestCel::new(0, (1, 1), &half);
        cel.opacity = 128;
        assert_eq!(
            draw(&[layer(1, 0, 0, 0, 255), cel.write(0)]),
            [0, 0, 255, 64]
        );
        // Older files say that layer opacity means nothing.
        let mut old = ase(
            32,
            (1, 1),
            &[layer(1, 0, 0, 0, 1), TestCel::new(0, (1, 1), &RED).write(0)],
        );
        old[14] = 0;
        assert_eq!(pixels(&old), [RED]);
    }

    #[test]
    fn hidden_layers_and_groups_show_nothing() {
        let red = |layer| TestCel::new(layer, (1, 1), &RED).write(0);
        let draw = |chunks: &[Vec<u8>]| pixels(&ase(32, (1, 1), chunks))[0];
        assert_eq!(draw(&[layer(0, 0, 0, 0, 255), red(0)]), NONE);
        // A reference layer.
        assert_eq!(draw(&[layer(65, 0, 0, 0, 255), red(0)]), NONE);
        // Hidden group, shown subgroup, shown layer; then a layer outside.
        let tree = [
            layer(0, 1, 0, 0, 255),
            layer(1, 1, 1, 0, 255),
            layer(1, 0, 2, 0, 255),
            layer(1, 0, 0, 0, 255),
        ];
        let with = |cel| draw(&[&tree[..], &[cel]].concat());
        assert_eq!(with(red(2)), NONE);
        assert_eq!(with(red(3)), RED);
        // Hidden layers may be of any kind.
        let odd = [layer(0, 0, 0, 1, 255), layer(0, 2, 0, 0, 255)];
        assert_eq!(draw(&[&odd[..], &[red(0), red(1)]].concat()), NONE);
        assert_eq!(
            refusal(&ase(32, (1, 1), &[layer(1, 0, 1, 0, 255)])),
            DAMAGED
        );
    }

    #[test]
    fn a_cel_can_be_lifted_past_a_layer() {
        let layers = [layer(1, 0, 0, 0, 255), layer(1, 0, 0, 0, 255)];
        let draw = |lift| {
            let mut red = TestCel::new(0, (1, 1), &RED);
            red.lift = lift;
            let cels = [red.write(0), TestCel::new(1, (1, 1), &BLUE).write(0)];
            pixels(&ase(32, (1, 1), &[&layers[..], &cels].concat()))[0]
        };
        assert_eq!(draw(0), BLUE);
        // Equal order: the lifted one wins.
        assert_eq!(draw(1), RED);
        assert_eq!(draw(-1), BLUE);
    }

    #[test]
    fn what_is_not_composited_is_refused() {
        let cel = |kind| TestCel::new(0, (1, 1), &RED).write(kind);
        let plain = layer(1, 0, 0, 0, 255);
        let refused = |layer: Vec<u8>, cel| refusal(&ase(32, (1, 1), &[layer, cel]));
        assert!(refused(plain.clone(), cel(3)).contains("tilemap"));
        assert!(refused(layer(1, 2, 0, 0, 255), cel(0)).contains("tilemap"));
        assert!(refused(layer(1, 0, 0, 1, 255), cel(0)).contains("blended"));
        assert_eq!(refused(plain.clone(), cel(1)), DAMAGED);
        assert_eq!(refused(cel(0), plain), DAMAGED);
        let group = [layer(1, 1, 0, 0, 128), layer(1, 0, 1, 0, 255)];
        let mut file = ase(32, (1, 1), &group);
        assert_eq!(pixels(&file), [NONE]);
        file[14] = 3;
        assert!(refusal(&file).contains("groups"));
    }

    #[test]
    fn grey_and_indexed_pixels() {
        let cel = TestCel::new(0, (2, 1), &[9, 255, 7, 80]).write(2);
        let file = ase(16, (2, 1), &[layer(1, 0, 0, 0, 255), cel]);
        assert_eq!(pixels(&file), [[9, 9, 9, 255], [7, 7, 7, 80]]);

        // Colours 0 to 2, the second with a name.
        let mut body = [3u32, 0, 2, 0, 0]
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect::<Vec<_>>();
        body.extend([0, 0, 10, 11, 12, 255]);
        body.extend([1, 0, 20, 21, 22, 255, 2, 0, b'h', b'i']);
        body.extend([0, 0, 30, 31, 32, 128]);
        let palette = chunk(0x2019, &body);
        let old = chunk(0x0004, &[1, 0, 0, 1, 99, 99, 99]);
        let draw = |flags, data: &[u8]| {
            let cel = TestCel::new(0, (3, 1), data).write(0);
            let layer = layer(flags, 0, 0, 0, 255);
            ase(8, (3, 1), &[palette.clone(), old.clone(), layer, cel])
        };
        let (first, second) = ([10, 11, 12, 255], [20, 21, 22, 255]);
        assert_eq!(
            pixels(&draw(1, &[0, 1, 2])),
            [NONE, second, [30, 31, 32, 128]]
        );
        // The background has no transparent colour.
        assert_eq!(pixels(&draw(9, &[0, 1, 1])), [first, second, second]);
        let missing = draw(1, &[0, 1, 3]);
        assert_eq!(decode(&missing, "").unwrap().unwrap_err(), NO_COLOUR);
    }

    #[test]
    fn old_palettes() {
        for (kind, stored, wide) in [(0x0004, 63, 63), (0x0011, 63, 255), (0x0011, 32, 130)] {
            // Two packets: colour 1, then colour 3.
            let body = [2, 0, 1, 1, stored, 0, 0, 1, 1, 0, stored, 0];
            let cel = TestCel::new(0, (2, 1), &[1, 3]).write(0);
            let file = ase(
                8,
                (2, 1),
                &[chunk(kind, &body), layer(1, 0, 0, 0, 255), cel],
            );
            assert_eq!(pixels(&file), [[wide, 0, 0, 255], [0, wide, 0, 255]]);
        }
    }

    fn half_life(format: u32, size: (u32, u32), data: &[u8]) -> Vec<u8> {
        let fields = [2, 2, format, 0, size.0, size.1, 1, 0, 1];
        let mut out = b"IDSP".to_vec();
        out.extend(fields.iter().flat_map(|word: &u32| word.to_le_bytes()));
        out.extend(256u16.to_le_bytes());
        out.extend((0..=255u8).flat_map(|v| [v, v / 2, 255 - v]));
        for word in [0, 0, 0, size.0, size.1] {
            out.extend(word.to_le_bytes());
        }
        out.extend(data);
        out
    }

    #[test]
    fn half_life_sprites() {
        let file = |format| half_life(format, (3, 1), &[0, 100, 255]);
        let plain = [[0, 0, 255, 255], [100, 50, 155, 255], [255, 127, 0, 255]];
        assert_eq!(pixels(&file(0)), plain);
        assert_eq!(pixels(&file(1)), plain);
        assert_eq!(
            pixels(&file(2)),
            [NONE, [255, 127, 0, 100], [255, 127, 0, 255]]
        );
        assert_eq!(pixels(&file(3)), [plain[0], plain[1], NONE]);
        let mut group = file(0);
        group[42 + 768] = 1;
        assert!(refusal(&group).contains("group"));
        assert_eq!(refusal(&file(0)[..832]), ENDS_EARLY);

        let found = |bytes: &[u8]| {
            let mut reader = Cursor::new(bytes);
            inspect(&mut Source::new(&mut reader).unwrap(), "").unwrap()
        };
        let info = found(&file(0));
        assert_eq!(info.format, "Half-Life sprite");
        assert_eq!(info.facts[0].value, "3 × 1");
        // Quake keeps its palette elsewhere.
        let mut quake = vec![0; 64];
        quake[..5].copy_from_slice(b"IDSP\x01");
        assert_eq!(found(&quake).format, "Quake sprite");
        assert!(decode(&quake, "").is_none());
    }

    #[test]
    fn size_is_refused_before_allocating() {
        for size in [(8193, 1), (8192, 2049), (0, 4)] {
            assert!(!offered(&ase(32, size, &[])));
            let size = (size.0.into(), size.1.into());
            assert!(!offered(&half_life(0, size, &[0; 64])));
        }
        // Many cels far larger than their data.
        let cel = TestCel::new(0, (-1, -1), &[0; 64]).write(2);
        let file = ase(32, (4, 4), &[layer(1, 0, 0, 0, 255), cel]);
        assert!(refusal(&file).contains("too large"));
    }

    #[test]
    fn damaged_files_do_not_panic() {
        let mut lifted = TestCel::new(0, (3, 2), &[0xA5; 24]);
        (lifted.at, lifted.lift) = ((-1, 1), 2);
        let files = [
            ase(
                32,
                (3, 3),
                &[
                    layer(1, 1, 0, 0, 255),
                    layer(1, 0, 1, 0, 200),
                    layer(1, 0, 0, 0, 255),
                    TestCel::new(1, (3, 3), &[0x5A; 36]).write(2),
                    lifted.write(0),
                ],
            ),
            ase(
                8,
                (2, 2),
                &[
                    chunk(0x0004, &[1, 0, 0, 2, 1, 2, 3, 4, 5, 6]),
                    chunk(
                        0x2019,
                        &[
                            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 9, 9,
                            9, 9, 1, 0, 65,
                        ],
                    ),
                    layer(9, 0, 0, 0, 255),
                    TestCel::new(0, (2, 2), &[0; 4]).write(2),
                ],
            ),
            half_life(3, (3, 3), &[1; 9]),
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut noise = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let check = |bytes: &[u8]| {
            let decoded = decode(bytes, "");
            assert!(offered(bytes) || !matches!(decoded, Some(Ok(_))));
        };
        for file in files {
            assert!(offered(&file));
            for end in 0..file.len() {
                check(&file[..end]);
            }
            for _ in 0..1000 {
                let mut bad = file.clone();
                for _ in 0..1 + noise() % 3 {
                    let at = noise() as usize % bad.len();
                    bad[at] = (noise() >> 24) as u8;
                }
                check(&bad);
            }
        }
    }
}
