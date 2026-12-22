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

pub mod request_flag {
    pub const BOLD: u16 = 1;
    pub const ITALIC: u16 = 2;
    pub const WIDE: u16 = 4;
    /// Coverage bytes follow instead of text.
    pub const MASK: u16 = 8;
}

/// A slot the drawing layer has to fill: 12 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphRequest {
    pub slot: u16,
    /// Bits from [`request_flag`].
    pub flags: u16,
    /// Byte offset of the text or coverage in the arena.
    pub text_off: u32,
    pub text_len: u32,
}

/// Entries of the direct-mapped cache in front of the hash map.
const RECENT: usize = 1024;

/// Colour bit of an instance's `glyph` field.
pub(crate) const COLOR_GLYPH: u32 = 1 << 16;

#[derive(Debug)]
pub(crate) struct Atlas {
    metrics: Metrics,
    mask: Option<MaskFn>,
    slot_px: usize,
    /// Slots the texture holds, slot 0 (nothing to draw) included.
    capacity: u32,
    next: u32,
    epoch: u32,
    /// Slot of printable ASCII by weight, slant and byte; 0 is not allocated yet.
    ascii: Box<[u16; 4 * 128]>,
    recent: Box<[(u32, u16); RECENT]>,
    single: HashMap<u32, u16>,
    clusters: HashMap<Box<[u32]>, u16>,
    cluster_key: Vec<u32>,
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
        let slot_w = 2 * cell_w + 2 * cell_w.div_ceil(2);
        let slot_h = cell_h + 4;
        let capacity = ((atlas_px / slot_w) * (atlas_px / slot_h)).min(1 << 16);
        if capacity < 2 {
            return Err(MetricsError(metrics));
        }
        Ok(Self {
            metrics,
            mask,
            slot_px: slot_w as usize * slot_h as usize,
            capacity,
            next: 1,
            epoch: 0,
            ascii: Box::new([0; 4 * 128]),
            recent: Box::new([(u32::MAX, 0); RECENT]),
            single: HashMap::new(),
            clusters: HashMap::new(),
            cluster_key: Vec::new(),
            color: vec![false; capacity as usize],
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

    /// Forgets every glyph; the drawing layer refills slots as they are asked for again.
    pub(crate) fn reset(&mut self) {
        self.next = 1;
        self.epoch = self.epoch.wrapping_add(1);
        self.ascii.fill(0);
        self.recent.fill((u32::MAX, 0));
        self.single.clear();
        self.clusters.clear();
        self.color.fill(false);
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

    fn allocate(&mut self, base: char, marks: &[char], style: u16) -> Result<u16, Full> {
        if self.next >= self.capacity {
            return Err(Full);
        }
        let slot = self.next as u16;
        self.next += 1;
        let start = self.arena.len();
        let mut flags = style;
        if let (Some(mask), true, 0) = (self.mask, marks.is_empty(), style & request_flag::WIDE) {
            self.arena.resize(start + self.slot_px, 0);
            let Metrics { cell_w, cell_h, .. } = self.metrics;
            if mask(base, cell_w, cell_h, &mut self.arena[start..]) {
                flags |= request_flag::MASK;
            } else {
                self.arena.truncate(start);
            }
        }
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
            text_off: start as u32,
            text_len: (self.arena.len() - start) as u32,
        });
        Ok(slot)
    }
}
