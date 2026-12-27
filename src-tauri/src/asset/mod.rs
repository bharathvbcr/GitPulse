// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a binary file is and what can be shown of it: audio, video, images,
//! game assets, fonts, archives and executables.
//!
//! Pure Rust over a [`Source`], with no Tauri, Git or filesystem access, so the
//! desktop viewer and the GPUI crates can share one implementation. The callers
//! that open files live in `engine::asset_read`.
//!
//! Every file here is untrusted. A parser reads through [`Source`], which
//! bounds one read, all reads together and their number, and returns `None`
//! rather than a short buffer, so a header that lies about a length can cost a
//! missing fact but not memory or time.

mod archive;
mod audio;
mod containers;
mod font;
mod game;
mod image;
pub mod mesh;
mod program;
mod sprite;
pub mod texture;
mod video;

use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};

/// Largest single read a parser may ask for.
const MAX_READ: usize = 4 * 1024 * 1024;
/// All bytes one inspection may read.
const MAX_TOTAL_READ: u64 = 16 * 1024 * 1024;
/// Reads one inspection may make, so a chain of tiny chunks ends.
const MAX_READS: u32 = 20_000;
/// Bytes kept from the start of the file for signature checks.
const HEAD_BYTES: usize = 4096;
/// Entries named for an archive; the total is reported beside them.
pub const MAX_ENTRIES: usize = 500;
/// Facts kept for one file, whatever its headers repeat.
const MAX_FACTS: usize = 40;
/// Longest text kept from inside a file (a tag, a title, an entry name).
const MAX_TEXT_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Audio,
    Video,
    Image,
    Texture,
    Model,
    Game,
    Font,
    Archive,
    Document,
    Program,
    Data,
    Unknown,
}

/// How the viewer can show the content, beyond the facts and the hex dump.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetPreview {
    None,
    /// Handed to an `<audio>` element.
    Audio,
    /// Handed to a `<video>` element.
    Video,
    /// Handed to an `<img>` element.
    Image,
    /// Decoded here by [`decode_picture`]; no browser engine reads it.
    Texture,
    /// Decoded here by [`mesh::decode`] and drawn on a WebGL canvas.
    Model,
    /// Loaded as a `FontFace`.
    Font,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetFact {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetEntry {
    pub name: String,
    pub size_bytes: Option<u64>,
}

/// The files inside an archive or a game package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetListing {
    pub entries: Vec<AssetEntry>,
    /// Every entry there is, or the count the header states. `None` when the
    /// walk stopped before counting them all.
    pub total: Option<u64>,
    /// `entries` is not all of them.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetInspection {
    pub kind: AssetKind,
    /// What the file is, as a person would say it: "WAV audio".
    pub format: String,
    /// A MIME type from this module, never one read out of the file.
    pub mime: String,
    pub size_bytes: u64,
    pub preview: AssetPreview,
    pub facts: Vec<AssetFact>,
    pub listing: Option<AssetListing>,
}

impl AssetInspection {
    pub(crate) fn new(kind: AssetKind, format: impl Into<String>, mime: &str) -> Self {
        Self {
            kind,
            format: format.into(),
            mime: mime.to_string(),
            size_bytes: 0,
            preview: AssetPreview::None,
            facts: Vec::new(),
            listing: None,
        }
    }

    pub(crate) fn preview(mut self, preview: AssetPreview) -> Self {
        self.preview = preview;
        self
    }

    /// Adds a fact; an empty value is left out.
    pub(crate) fn fact(&mut self, label: &str, value: impl Into<String>) {
        let value = clean_text(&value.into());
        if !value.is_empty() && self.facts.len() < MAX_FACTS {
            self.facts.push(AssetFact {
                label: label.to_string(),
                value,
            });
        }
    }
}

/// `Read + Seek` as one object-safe trait.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Bounded random access to one file.
pub struct Source<'a> {
    inner: &'a mut dyn ReadSeek,
    len: u64,
    head: Vec<u8>,
    read_bytes: u64,
    reads: u32,
}

impl<'a> Source<'a> {
    pub fn new(inner: &'a mut dyn ReadSeek) -> std::io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        let mut source = Self {
            inner,
            len,
            head: Vec::new(),
            read_bytes: 0,
            reads: 0,
        };
        let want = usize::try_from(len).unwrap_or(HEAD_BYTES).min(HEAD_BYTES);
        source.inner.seek(SeekFrom::Start(0))?;
        let mut head = vec![0; want];
        source.inner.read_exact(&mut head)?;
        source.head = head;
        Ok(source)
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Up to the first 4096 bytes.
    pub(crate) fn head(&self) -> &[u8] {
        &self.head
    }

    /// Exactly `n` bytes at `offset`, or `None` when they are not all there or
    /// the inspection has read enough.
    pub(crate) fn read_at(&mut self, offset: u64, n: usize) -> Option<Vec<u8>> {
        let end = offset.checked_add(n as u64)?;
        if n > MAX_READ || end > self.len {
            return None;
        }
        if end <= self.head.len() as u64 {
            let start = usize::try_from(offset).ok()?;
            return Some(self.head[start..start + n].to_vec());
        }
        if self.reads >= MAX_READS || self.read_bytes + n as u64 > MAX_TOTAL_READ {
            return None;
        }
        self.reads += 1;
        self.read_bytes += n as u64;
        self.inner.seek(SeekFrom::Start(offset)).ok()?;
        let mut out = vec![0; n];
        self.inner.read_exact(&mut out).ok()?;
        Some(out)
    }

    /// Up to `n` bytes at `offset`; shorter at the end of the file, empty past
    /// it or when the inspection has read enough.
    pub(crate) fn read_up_to(&mut self, offset: u64, n: usize) -> Vec<u8> {
        let left = usize::try_from(self.len.saturating_sub(offset)).unwrap_or(usize::MAX);
        self.read_at(offset, n.min(left).min(MAX_READ))
            .unwrap_or_default()
    }
}

/// Little- and big-endian field reads that answer `None` past the end.
pub(crate) mod field {
    fn take<const N: usize>(b: &[u8], at: usize) -> Option<[u8; N]> {
        b.get(at..at.checked_add(N)?)?.try_into().ok()
    }
    pub fn u16le(b: &[u8], at: usize) -> Option<u16> {
        take(b, at).map(u16::from_le_bytes)
    }
    pub fn u16be(b: &[u8], at: usize) -> Option<u16> {
        take(b, at).map(u16::from_be_bytes)
    }
    pub fn u32le(b: &[u8], at: usize) -> Option<u32> {
        take(b, at).map(u32::from_le_bytes)
    }
    pub fn u32be(b: &[u8], at: usize) -> Option<u32> {
        take(b, at).map(u32::from_be_bytes)
    }
    pub fn u64le(b: &[u8], at: usize) -> Option<u64> {
        take(b, at).map(u64::from_le_bytes)
    }
    pub fn u64be(b: &[u8], at: usize) -> Option<u64> {
        take(b, at).map(u64::from_be_bytes)
    }
}

/// Text from inside a file, made safe to show: control and direction-changing
/// characters dropped, whitespace trimmed, length capped.
pub(crate) fn clean_text(text: &str) -> String {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .take(MAX_TEXT_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// `3:07` or `1:02:09`; under ten seconds keeps two decimals (`0.42 s`), which
/// is where most sound effects are.
pub(crate) fn duration_text(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 || seconds > 1.0e9 {
        return String::new();
    }
    if seconds < 10.0 {
        return format!("{seconds:.2} s");
    }
    let total = seconds.round() as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `Mono`, `Stereo`, or the count.
pub(crate) fn channels_text(channels: u32) -> String {
    match channels {
        0 => String::new(),
        1 => "Mono".into(),
        2 => "Stereo".into(),
        n => format!("{n} channels"),
    }
}

/// `44.1 kHz`.
pub(crate) fn hertz_text(hz: u32) -> String {
    match hz {
        0 => String::new(),
        1..=999 => format!("{hz} Hz"),
        _ => format!("{} kHz", f64::from(hz) / 1000.0),
    }
}

/// The lowercase extension of `path`, or an empty string.
pub(crate) fn extension(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Names the file and reads its facts. The content decides; the extension only
/// separates formats that share a signature or have none.
pub fn inspect(path: &str, source: &mut Source) -> AssetInspection {
    let ext = extension(path);
    // Signature-led families first; `game` and `texture` hold the formats that
    // need the extension, so they come after everything a signature settles.
    let families: [fn(&mut Source, &str) -> Option<AssetInspection>; 9] = [
        image::inspect,
        audio::inspect,
        video::inspect,
        font::inspect,
        game::inspect,
        sprite::inspect,
        archive::inspect,
        program::inspect,
        texture::inspect,
    ];
    let mut found = families
        .iter()
        .find_map(|family| family(source, &ext))
        .unwrap_or_else(|| {
            AssetInspection::new(
                AssetKind::Unknown,
                "Binary file",
                "application/octet-stream",
            )
        });
    found.size_bytes = source.len();
    // Asked only of game art: a picture inside a ZIP or a program is not one.
    if found.preview == AssetPreview::None
        && matches!(
            found.kind,
            AssetKind::Texture | AssetKind::Model | AssetKind::Game | AssetKind::Image
        )
    {
        if containers::can_decode(source, &ext) || sprite::can_decode(source, &ext) {
            found.preview = AssetPreview::Texture;
        } else if mesh::can_decode(source, &ext) {
            found.preview = AssetPreview::Model;
        }
    }
    found
}

/// The pixels of a file whose preview is [`AssetPreview::Texture`].
pub fn decode_picture(bytes: &[u8], ext: &str) -> Result<texture::Decoded, String> {
    containers::decode(bytes, ext)
        .or_else(|| sprite::decode(bytes, ext))
        .unwrap_or_else(|| texture::decode(bytes, ext))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn inspect_bytes(path: &str, bytes: &[u8]) -> AssetInspection {
        let mut reader = Cursor::new(bytes);
        inspect(path, &mut Source::new(&mut reader).unwrap())
    }

    #[test]
    fn a_source_never_hands_out_a_short_or_unbounded_read() {
        let mut reader = Cursor::new(vec![7u8; 10_000]);
        let mut source = Source::new(&mut reader).unwrap();
        assert_eq!(source.head().len(), HEAD_BYTES);
        assert_eq!(source.read_at(9_990, 10).unwrap().len(), 10);
        assert!(source.read_at(9_991, 10).is_none());
        assert!(source.read_at(u64::MAX, 1).is_none());
        assert!(source.read_at(0, MAX_READ + 1).is_none());
        assert_eq!(source.read_up_to(9_991, 10).len(), 9);
        assert!(source.read_up_to(10_001, 10).is_empty());
    }

    #[test]
    fn a_source_stops_after_its_read_count_and_its_total() {
        let mut reader = Cursor::new(vec![0u8; 5 * 1024 * 1024]);
        let mut source = Source::new(&mut reader).unwrap();
        let whole = (0..10)
            .filter(|_| source.read_at(8192, MAX_READ).is_some())
            .count();
        assert_eq!(whole, 4);
        let mut source = Source::new(&mut reader).unwrap();
        let small = (0..MAX_READS + 5)
            .filter(|_| source.read_at(8192, 1).is_some())
            .count();
        assert_eq!(small, MAX_READS as usize);
    }

    /// An uncompressed TGA opens with the bytes of a cursor file, and the image
    /// family runs first.
    #[test]
    fn a_tga_is_not_taken_for_a_cursor() {
        let mut tga = vec![0u8; 18];
        tga[2] = 2;
        tga[12] = 4;
        tga[14] = 4;
        tga[16] = 32;
        tga[17] = 8;
        tga.resize(18 + 64, 200);
        let found = inspect_bytes("wall.tga", &tga);
        assert_eq!(found.kind, AssetKind::Texture);
        assert_eq!(found.preview, AssetPreview::Texture);
    }

    #[test]
    fn unrelated_bytes_stay_unknown_under_any_extension() {
        let noise: Vec<u8> = (0..4000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        for bytes in [&noise[..], &[0u8; 512], &[0u8; 1], &[]] {
            for ext in [
                "wav", "mp3", "mp4", "tga", "ttf", "zip", "bsp", "wad", "sfc", "ico", "mod", "bin",
                "tar", "3ds", "stl",
            ] {
                let found = inspect_bytes(&format!("x.{ext}"), bytes);
                assert_eq!(found.kind, AssetKind::Unknown, "{ext}: {}", found.format);
            }
        }
    }

    #[test]
    fn text_from_a_file_cannot_reorder_or_break_the_page() {
        assert_eq!(clean_text("  a\u{202E}b\u{2066}\n\tc\0 "), "abc");
        assert_eq!(clean_text(&"x".repeat(5000)).len(), MAX_TEXT_CHARS);
    }

    #[test]
    fn numbers_read_as_a_person_says_them() {
        assert_eq!(duration_text(0.424), "0.42 s");
        assert_eq!(duration_text(187.2), "3:07");
        assert_eq!(duration_text(3729.0), "1:02:09");
        assert_eq!(duration_text(f64::NAN), "");
        assert_eq!(hertz_text(44_100), "44.1 kHz");
        assert_eq!(channels_text(6), "6 channels");
        assert_eq!(extension("a.b/C.WAV"), "wav");
        assert_eq!(extension(".wav"), "");
    }
}
