// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Glyph atlas allocation: which slot a piece of text has, and what the drawing layer still
//! has to rasterise. Layout and flags are fixed by `DRAW.md`.

use std::collections::HashMap;

/// Draws a box, block, braille or Powerline character as slot-sized coverage, or returns
/// `false` for a character it does not know. Arguments: character, cell width, cell height,
/// `slot_w * slot_h` zeroed bytes.
pub type MaskFn = fn(char, u32, u32, &mut [u8]) -> bool;

/// Pixel sizes the frame and the atlas are laid out with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metrics {
    /// Cell width in device pixels.
    pub cell_w: u32,
    /// Cell height in device pixels.
    pub cell_h: u32,
    /// Side of the square atlas texture in pixels.
    pub atlas_px: u32,
}

/// Metrics that leave no room for a glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricsError(pub Metrics);

impl std::fmt::Display for MetricsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Metrics {
            cell_w,
            cell_h,
            atlas_px,
        } = self.0;
        write!(
            f,
            "a {atlas_px} px atlas has no usable slot for {cell_w}x{cell_h} px cells"
        )
    }
}

impl std::error::Error for MetricsError {}

/// Largest cell side and atlas side accepted.
const MAX_CELL_PX: u32 = 1024;
const MAX_ATLAS_PX: u32 = 16_384;

/// Maximum number of terminal cells coalesced into a single multi-cell glyph run.
pub const MAX_SPAN_CELLS: usize = 8;

/// Bit shift of `(span - 1)` in an instance's `glyph` field (4 bits: 18..=21).
pub(crate) const SPAN_SHIFT: u32 = 18;

pub mod request_flag {
    pub const BOLD: u16 = 1;
    pub const ITALIC: u16 = 2;
    pub const WIDE: u16 = 4;
    /// Coverage bytes follow instead of text.
    pub const MASK: u16 = 8;
}

/// A slot the drawing layer has to fill: 24 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphRequest {
    pub slot: u16,
    /// Bits from [`request_flag`].
    pub flags: u16,
    /// Pixel coordinates and size of this glyph's rectangle in the atlas texture.
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    /// Number of terminal cells this glyph spans (1 for narrow, 2 for wide, 2..=8 for ligature runs).
    pub span: u16,
    pub _pad: u16,
    /// Byte offset of the text or coverage in the arena.
    pub text_off: u32,
    pub text_len: u32,
}

const _: () = assert!(std::mem::size_of::<GlyphRequest>() == 24);

/// Entries of the direct-mapped cache in front of the hash map.
const RECENT: usize = 1024;

/// Colour bit of an instance's `glyph` field.
pub(crate) const COLOR_GLYPH: u32 = 1 << 16;

/// Stack-allocated lookup key for a multi-cell ASCII ligature run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RunKey {
    style: u8,
    len: u8,
    bytes: [u8; MAX_SPAN_CELLS],
}

#[derive(Debug)]
pub(crate) struct Atlas {
    metrics: Metrics,
    mask: Option<MaskFn>,
    pad_x: u32,
    slot_h: u32,
    mask_w: u32,
    mask_px: usize,
    cursor_x: u32,
    cursor_y: u32,
    next: u32,
    epoch: u32,
    /// Slot of printable ASCII by weight, slant and byte; 0 is not allocated yet.
    ascii: Box<[u16; 4 * 128]>,
    recent: Box<[(u32, u16); RECENT]>,
    single: HashMap<u32, u16>,
    clusters: HashMap<Box<[u32]>, u16>,
    cluster_key: Vec<u32>,
    runs: HashMap<RunKey, u16>,
    color: Vec<bool>,
    pub(crate) requests: Vec<GlyphRequest>,
    pub(crate) arena: Vec<u8>,
}

/// The atlas has no free slot left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Full;

impl Atlas {
    pub(crate) fn new(metrics: Metrics, mask: Option<MaskFn>) -> Result<Self, MetricsError> {
        let Metrics {
            cell_w,
            cell_h,
            atlas_px,
        } = metrics;
        let sane = (1..=MAX_CELL_PX).contains(&cell_w)
            && (1..=MAX_CELL_PX).contains(&cell_h)
            && atlas_px <= MAX_ATLAS_PX;
        if !sane {
            return Err(MetricsError(metrics));
        }
        let pad_x = cell_w.div_ceil(2);
        let mask_w = 2 * cell_w + 2 * pad_x;
        let slot_h = cell_h + 4;
        if atlas_px < mask_w || atlas_px < slot_h {
            return Err(MetricsError(metrics));
        }
        Ok(Self {
            metrics,
            mask,
            pad_x,
            slot_h,
            mask_w,
            mask_px: mask_w as usize * slot_h as usize,
            cursor_x: 0,
            cursor_y: 0,
            next: 1,
            epoch: 0,
            ascii: Box::new([0; 4 * 128]),
            recent: Box::new([(u32::MAX, 0); RECENT]),
            single: HashMap::new(),
            clusters: HashMap::new(),
            cluster_key: Vec::new(),
            runs: HashMap::new(),
            color: vec![false],
            requests: Vec::new(),
            arena: Vec::new(),
        })
    }

    pub(crate) fn metrics(&self) -> Metrics {
        self.metrics
    }

    pub(crate) fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Largest multi-cell span whose padded pixel width fits inside `atlas_px`.
    #[inline]
    pub(crate) fn max_span_cells(&self) -> usize {
        let usable = self.metrics.atlas_px.saturating_sub(2 * self.pad_x);
        ((usable / self.metrics.cell_w) as usize).clamp(1, MAX_SPAN_CELLS)
    }

    /// Forgets every glyph; the drawing layer refills slots as they are asked for again.
    pub(crate) fn reset(&mut self) {
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.next = 1;
        self.epoch = self.epoch.wrapping_add(1);
        self.ascii.fill(0);
        self.recent.fill((u32::MAX, 0));
        self.single.clear();
        self.clusters.clear();
        self.runs.clear();
        self.color.truncate(1);
        self.requests.clear();
        self.arena.clear();
    }

    /// Marks `slot` as a colour glyph. False when no such slot is in use.
    pub(crate) fn set_color(&mut self, slot: u16) -> bool {
        let used = slot != 0 && (slot as u32) < self.next;
        if used {
            self.color[slot as usize] = true;
        }
        used
    }

    /// The instance `glyph` bits 0 to 16 for a character with its marks; `style` holds
    /// [`request_flag`] bits.
    #[inline]
    pub(crate) fn glyph(&mut self, base: char, marks: &[char], style: u16) -> Result<u32, Full> {
        if marks.is_empty() && base.is_ascii() && style & request_flag::WIDE == 0 {
            let at = (style as usize & 3) * 128 + base as usize;
            let slot = match self.ascii[at] {
                0 => {
                    let slot = self.allocate(base, marks, style)?;
                    self.ascii[at] = slot;
                    slot
                }
                slot => slot,
            };
            return Ok(self.bits(slot));
        }
        self.uncommon(base, marks, style).map(|s| self.bits(s))
    }

    /// The instance `glyph` word (slot, colour bit, and span bits 18..=21) for a contiguous
    /// multi-cell ASCII run (`2..=MAX_SPAN_CELLS` bytes).
    #[inline]
    pub(crate) fn run(&mut self, text: &[u8], style: u16) -> Result<u32, Full> {
        let span = text.len();
        debug_assert!((2..=MAX_SPAN_CELLS).contains(&span));
        let style_bits = style & (request_flag::BOLD | request_flag::ITALIC);
        let mut bytes = [0u8; MAX_SPAN_CELLS];
        bytes[..span].copy_from_slice(text);
        let key = RunKey {
            style: style_bits as u8,
            len: span as u8,
            bytes,
        };
        let slot = match self.runs.get(&key) {
            Some(&slot) => slot,
            None => {
                let w = span as u32 * self.metrics.cell_w + 2 * self.pad_x;
                let (slot, x, y) = self.alloc_rect(w)?;
                let start = self.arena.len();
                self.arena.extend_from_slice(text);
                self.requests.push(GlyphRequest {
                    slot,
                    flags: style_bits,
                    x,
                    y,
                    w: w as u16,
                    h: self.slot_h as u16,
                    span: span as u16,
                    _pad: 0,
                    text_off: start as u32,
                    text_len: span as u32,
                });
                self.runs.insert(key, slot);
                slot
            }
        };
        Ok(self.bits(slot) | (((span as u32 - 1) & 0xf) << SPAN_SHIFT))
    }

    fn bits(&self, slot: u16) -> u32 {
        let color = if self.color[slot as usize] {
            COLOR_GLYPH
        } else {
            0
        };
        slot as u32 | color
    }

    fn uncommon(&mut self, base: char, marks: &[char], style: u16) -> Result<u16, Full> {
        let key = base as u32 | (style as u32) << 21;
        if marks.is_empty() {
            let recent = (key ^ (key >> 10)) as usize % RECENT;
            if self.recent[recent].0 == key {
                return Ok(self.recent[recent].1);
            }
            let slot = match self.single.get(&key) {
                Some(&slot) => slot,
                None => {
                    let slot = self.allocate(base, marks, style)?;
                    self.single.insert(key, slot);
                    slot
                }
            };
            self.recent[recent] = (key, slot);
            return Ok(slot);
        }
        let mut cluster = std::mem::take(&mut self.cluster_key);
        cluster.clear();
        cluster.push(key);
        cluster.extend(marks.iter().map(|&m| m as u32));
        let slot = match self.clusters.get(cluster.as_slice()) {
            Some(&slot) => Ok(slot),
            None => self.allocate(base, marks, style).inspect(|&slot| {
                self.clusters.insert(cluster.as_slice().into(), slot);
            }),
        };
        self.cluster_key = cluster;
        slot
    }

    fn alloc_rect(&mut self, w: u32) -> Result<(u16, u16, u16), Full> {
        if self.next >= (1 << 16)
            || w > self.metrics.atlas_px
            || self.slot_h > self.metrics.atlas_px
        {
            return Err(Full);
        }
        if self.cursor_x + w > self.metrics.atlas_px {
            self.cursor_x = 0;
            self.cursor_y += self.slot_h;
        }
        if self.cursor_y + self.slot_h > self.metrics.atlas_px {
            return Err(Full);
        }
        let (x, y) = (self.cursor_x as u16, self.cursor_y as u16);
        self.cursor_x += w;
        let slot = self.next as u16;
        self.next += 1;
        self.color.push(false);
        Ok((slot, x, y))
    }

    fn allocate(&mut self, base: char, marks: &[char], style: u16) -> Result<u16, Full> {
        let start = self.arena.len();
        let mut flags = style;
        let mut w = if style & request_flag::WIDE != 0 {
            2 * self.metrics.cell_w + 2 * self.pad_x
        } else {
            self.metrics.cell_w + 2 * self.pad_x
        };
        let span = if style & request_flag::WIDE != 0 {
            2
        } else {
            1
        };
        if let (Some(mask), true, 0) = (self.mask, marks.is_empty(), style & request_flag::WIDE) {
            self.arena.resize(start + self.mask_px, 0);
            let Metrics { cell_w, cell_h, .. } = self.metrics;
            if mask(base, cell_w, cell_h, &mut self.arena[start..]) {
                flags |= request_flag::MASK;
                w = self.mask_w;
            } else {
                self.arena.truncate(start);
            }
        }
        let (slot, x, y) = match self.alloc_rect(w) {
            Ok(placed) => placed,
            Err(Full) => {
                self.arena.truncate(start);
                return Err(Full);
            }
        };
        if flags & request_flag::MASK == 0 {
            let mut utf8 = [0u8; 4];
            for ch in std::iter::once(&base).chain(marks) {
                self.arena
                    .extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
            }
        }
        self.requests.push(GlyphRequest {
            slot,
            flags,
            x,
            y,
            w: w as u16,
            h: self.slot_h as u16,
            span,
            _pad: 0,
            text_off: start as u32,
            text_len: (self.arena.len() - start) as u32,
        });
        Ok(slot)
    }
}
