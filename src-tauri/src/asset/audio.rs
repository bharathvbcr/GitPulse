// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sound: recordings, tracker modules, MIDI and the banks game engines ship.
//!
//! Ogg is decided here even when it holds Theora, and [`super::video`] decides
//! ISO media, Matroska and ASF even when they hold only sound: one walk of a
//! container answers both questions, so neither file repeats the other's.

use super::field::{u16be, u16le, u32be, u32le, u64be, u64le};
use super::{
    channels_text, duration_text, hertz_text, AssetEntry, AssetInspection, AssetKind, AssetListing,
    AssetPreview, Source, MAX_ENTRIES,
};

/// Chunks read from one RIFF-like container.
const MAX_CHUNKS: usize = 512;
/// Most of one tag block that is read; the rest of a large one is cover art.
const TAG_BYTES: usize = 64 * 1024;
/// Formats with no page or length worth trusting are counted frame by frame up
/// to this many bytes.
const COUNT_BYTES: usize = 1024 * 1024;

pub(super) fn inspect(src: &mut Source, ext: &str) -> Option<AssetInspection> {
    let head = src.head().to_vec();
    match head.get(..4)? {
        b"RIFF" | b"RIFX" | b"RF64" | b"BW64" => return riff(src, &head, ext),
        b"FORM" => return aiff(src, &head),
        b"fLaC" => return Some(flac(src, 0)),
        b"OggS" if head.get(4) == Some(&0) => return Some(ogg(src, ext)),
        b"MThd" => return midi(&head),
        b".snd" => return au(src, &head),
        b"caff" => return caf(src, &head),
        b"IMPM" => return Some(impulse_tracker(&head)),
        b"FSB5" | b"FSB4" | b"FSB3" => return fmod_sound_bank(src, &head),
        b"BKHD" => return wwise_bank(src, &head),
        b"#!AM" => return amr(src, &head),
        _ => {}
    }
    if head.starts_with(b"Extended Module: ") && head.get(37) == Some(&0x1A) {
        return Some(fast_tracker(&head));
    }
    scream_tracker(&head)
        .or_else(|| mpeg_audio(src, &head, ext))
        .or_else(|| pro_tracker(&head))
}

// --- Shared by both media files ---------------------------------------------

/// What a stream turned out to hold. Every field is optional by being empty, so
/// a parser fills in what it could read and [`Media::apply`] shows only that.
#[derive(Default)]
pub(super) struct Media {
    pub seconds: Option<f64>,
    /// `seconds` was worked out from a bitrate or a clock, not stated.
    pub estimated: bool,
    pub dimensions: Option<(u32, u32)>,
    pub frame_rate: Option<f64>,
    pub video_codec: String,
    pub audio_codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    pub bitrate: String,
    pub tags: Tags,
}

#[derive(Default)]
pub(super) struct Tags {
    pub title: String,
    pub artist: String,
    pub album: String,
}

impl Media {
    pub fn apply(self, mut out: AssetInspection) -> AssetInspection {
        if let Some(seconds) = self.seconds.filter(|s| *s > 0.0) {
            let text = duration_text(seconds);
            if self.estimated && !text.is_empty() {
                out.fact("Duration", format!("about {text}"));
            } else {
                out.fact("Duration", text);
            }
        }
        if let Some((w, h)) = self.dimensions.filter(|(w, h)| *w > 0 && *h > 0) {
            out.fact("Dimensions", format!("{w} × {h}"));
        }
        if let Some(rate) = self.frame_rate {
            out.fact("Frame rate", frame_rate_text(rate));
        }
        out.fact("Video codec", self.video_codec);
        let codec_label = if out.kind == AssetKind::Audio {
            "Codec"
        } else {
            "Audio codec"
        };
        out.fact(codec_label, self.audio_codec);
        out.fact("Sample rate", hertz_text(self.sample_rate));
        out.fact("Channels", channels_text(self.channels));
        if self.bits > 0 {
            out.fact("Bit depth", format!("{}-bit", self.bits));
        }
        out.fact("Bitrate", self.bitrate);
        out.fact("Title", self.tags.title);
        out.fact("Artist", self.tags.artist);
        out.fact("Album", self.tags.album);
        out
    }
}

/// `29.97 fps`; nothing for a rate no video has.
fn frame_rate_text(rate: f64) -> String {
    if !rate.is_finite() || !(0.01..=1000.0).contains(&rate) {
        return String::new();
    }
    let text = format!("{rate:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text} fps")
}

/// `a / b`, or nothing when `b` is zero.
pub(super) fn ratio(a: u64, b: u64) -> Option<f64> {
    (b != 0).then(|| a as f64 / b as f64)
}

/// Up to `n` bytes at `at`; empty past the end.
pub(super) fn part(b: &[u8], at: usize, n: usize) -> &[u8] {
    let end = at.saturating_add(n).min(b.len());
    b.get(at..end).unwrap_or_default()
}

pub(super) fn four(b: &[u8], at: usize) -> Option<[u8; 4]> {
    b.get(at..at.checked_add(4)?)?.try_into().ok()
}

/// One byte per character up to the first NUL. Module titles are really CP437,
/// which differs only above ASCII.
pub(super) fn latin1(b: &[u8]) -> String {
    b.iter()
        .take_while(|c| **c != 0)
        .map(|c| char::from(*c))
        .collect()
}

pub(super) fn utf8(b: &[u8]) -> String {
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(part(b, 0, end)).into_owned()
}

/// UTF-16 up to the first NUL.
pub(super) fn utf16(b: &[u8], big_endian: bool) -> String {
    let read = if big_endian { u16be } else { u16le };
    let units: Vec<u16> = (0..b.len() / 2)
        .map_while(|i| read(b, i * 2))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Whether the text could be the four-character code it is read as.
pub(super) fn fourcc_text(code: [u8; 4]) -> String {
    if code.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        latin1(&code)
    } else {
        String::new()
    }
}

pub(super) struct Chunk {
    pub id: [u8; 4],
    pub body: u64,
    /// Bytes really there, which a truncated file has fewer of than it states.
    pub size: u64,
}

/// How a family of chunked containers writes its headers.
#[derive(Clone, Copy, Default)]
pub(super) struct ChunkStyle {
    pub big_endian: bool,
    /// Odd chunks are followed by one byte of padding.
    pub padded: bool,
    /// The size of a `data` chunk too large for its own 32-bit field.
    pub long_data: Option<u64>,
}

/// The chunks between `at` and `end`, headers only.
pub(super) fn chunks(src: &mut Source, mut at: u64, end: u64, style: ChunkStyle) -> Vec<Chunk> {
    let end = end.min(src.len());
    let mut found = Vec::new();
    while found.len() < MAX_CHUNKS && at < end {
        let Some(header) = src.read_at(at, 8) else {
            break;
        };
        let size = if style.big_endian {
            u32be(&header, 4)
        } else {
            u32le(&header, 4)
        };
        let (Some(id), Some(size)) = (four(&header, 0), size) else {
            break;
        };
        let stated = match style.long_data {
            Some(long) if size == u32::MAX && id == *b"data" => long,
            _ => u64::from(size),
        };
        let body = at.saturating_add(8);
        found.push(Chunk {
            id,
            body,
            size: stated.min(end.saturating_sub(body)),
        });
        let padding = u64::from(style.padded) & (stated & 1);
        at = body.saturating_add(stated).saturating_add(padding);
    }
    found
}

/// The start of a chunk, up to `most` bytes.
pub(super) fn chunk_bytes(src: &mut Source, chunk: &Chunk, most: usize) -> Vec<u8> {
    let n = usize::try_from(chunk.size).unwrap_or(most).min(most);
    src.read_up_to(chunk.body, n)
}

/// The WAVEFORMATEX at the start of a `fmt ` chunk, an AVI stream format or an
/// ASF audio stream.
pub(super) struct WaveFormat {
    pub tag: u16,
    pub channels: u32,
    pub rate: u32,
    pub bytes_per_second: u32,
    pub block: u16,
    pub bits: u32,
}

pub(super) fn wave_format(b: &[u8], big_endian: bool) -> Option<WaveFormat> {
    let (short, long) = if big_endian {
        (
            u16be as fn(&[u8], usize) -> Option<u16>,
            u32be as fn(&[u8], usize) -> Option<u32>,
        )
    } else {
        (u16le as _, u32le as _)
    };
    Some(WaveFormat {
        tag: short(b, 0)?,
        channels: short(b, 2)?.into(),
        rate: long(b, 4)?,
        bytes_per_second: long(b, 8)?,
        block: short(b, 12)?,
        bits: short(b, 14).unwrap_or(0).into(),
    })
}

/// The name of a registered wave format, or its number when it has none here.
pub(super) fn wave_codec(tag: u16) -> String {
    let name = match tag {
        0x0001 => "PCM",
        0x0002 => "Microsoft ADPCM",
        0x0003 => "Floating-point PCM",
        0x0006 => "A-law",
        0x0007 => "µ-law",
        0x0011 => "IMA ADPCM",
        0x0031 => "GSM 6.10",
        0x0050 => "MPEG audio",
        0x0055 => "MP3",
        0x0069 => "Xbox ADPCM",
        0x00FF | 0x1610 | 0xA106 => "AAC",
        0x0160 | 0x0161 => "Windows Media Audio",
        0x0162 => "Windows Media Audio Professional",
        0x0163 => "Windows Media Audio Lossless",
        0x000A => "Windows Media Audio Voice",
        0x0165 => "XMA",
        0x0166 => "XMA2",
        0x0270 => "ATRAC3",
        0x2000 => "AC-3",
        0x2001 => "DTS",
        0xF1AC => "FLAC",
        _ => return format!("Codec 0x{tag:04X}"),
    };
    name.into()
}

/// Title, artist and album from a Vorbis comment block, which FLAC, Ogg and
/// Opus all share.
fn vorbis_comments(b: &[u8]) -> Tags {
    let mut tags = Tags::default();
    let vendor = u32le(b, 0).and_then(|n| usize::try_from(n).ok());
    let Some(mut at) = vendor.and_then(|n| n.checked_add(4)) else {
        return tags;
    };
    let count = u32le(b, at).unwrap_or(0);
    at = at.saturating_add(4);
    // Each round consumes at least the four length bytes, so `b` bounds this.
    for _ in 0..count {
        let Some(n) = u32le(b, at).and_then(|n| usize::try_from(n).ok()) else {
            break;
        };
        at = at.saturating_add(4);
        let Some(entry) = at.checked_add(n).and_then(|end| b.get(at..end)) else {
            break;
        };
        at = at.saturating_add(n);
        let Some(eq) = entry.iter().take(16).position(|c| *c == b'=') else {
            continue;
        };
        let slot = match part(entry, 0, eq).to_ascii_uppercase().as_slice() {
            b"TITLE" => &mut tags.title,
            b"ARTIST" => &mut tags.artist,
            b"ALBUM" => &mut tags.album,
            _ => continue,
        };
        if slot.is_empty() {
            *slot = utf8(part(entry, eq.saturating_add(1), 1024));
        }
    }
    tags
}

// --- RIFF: WAV, Wwise media, SoundFont, FMOD bank ----------------------------

fn riff(src: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    match &four(head, 8)? {
        b"WAVE" | b"XWMA" => Some(wave(src, head, ext)),
        b"FEV " => Some(fmod_bank(src)),
        b"sfbk" => Some(sound_font(src)),
        _ => None,
    }
}

/// Codec numbers only Audiokinetic's encoder writes.
fn wwise_codec(tag: u16) -> Option<&'static str> {
    Some(match tag {
        0xFFFF => "Wwise Vorbis",
        0x3039..=0x3041 => "Wwise Opus",
        0x8311 => "Wwise PTADPCM",
        _ => return None,
    })
}

fn wave(src: &mut Source, head: &[u8], ext: &str) -> AssetInspection {
    let big_endian = head.starts_with(b"RIFX");
    let long = head.starts_with(b"RF64") || head.starts_with(b"BW64");
    let xwma = four(head, 8) == Some(*b"XWMA");
    let style = ChunkStyle {
        big_endian,
        padded: true,
        long_data: (long && four(head, 12) == Some(*b"ds64"))
            .then(|| u64le(head, 28))
            .flatten(),
    };
    let long_u32 = if big_endian { u32be } else { u32le };
    let end = src.len();
    let mut media = Media::default();
    let mut format = None;
    let mut fmt = Vec::new();
    let (mut samples, mut data, mut cues) = (0, None, 0);
    let mut looped = String::new();
    for chunk in chunks(src, 12, end, style) {
        match &chunk.id {
            b"fmt " => {
                fmt = chunk_bytes(src, &chunk, 128);
                format = wave_format(&fmt, big_endian);
            }
            b"data" => data = data.or(Some(chunk.size)),
            b"fact" => {
                let b = chunk_bytes(src, &chunk, 4);
                samples = long_u32(&b, 0).unwrap_or(0);
            }
            b"smpl" => {
                let b = chunk_bytes(src, &chunk, 60);
                if let (Some(count @ 1..), Some(from), Some(to)) =
                    (long_u32(&b, 28), long_u32(&b, 44), long_u32(&b, 48))
                {
                    looped = format!("Samples {from} to {to}");
                    if count > 1 {
                        looped.push_str(&format!(" (first of {count})"));
                    }
                }
            }
            b"cue " => {
                let b = chunk_bytes(src, &chunk, 4);
                cues = long_u32(&b, 0).unwrap_or(0);
            }
            b"LIST" => list_info(src, &chunk, &mut media.tags),
            _ => {}
        }
    }

    let mut wwise = ext == "wem";
    let mut playable = false;
    if let Some(f) = &format {
        media.sample_rate = f.rate;
        media.channels = f.channels;
        let mut tag = f.tag;
        if tag == 0xFFFE {
            // The real codec is the first two bytes of the sub-format GUID,
            // but only when the rest is Microsoft's base GUID.
            const BASE: [u8; 14] = [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71];
            if part(&fmt, 26, 14) == BASE {
                tag = u16le(&fmt, 24).unwrap_or(tag);
            } else if wwise {
                tag = 1;
            }
        }
        if let Some(name) = wwise_codec(tag) {
            wwise = true;
            media.audio_codec = name.into();
        } else if tag != 0xFFFE {
            media.audio_codec = wave_codec(tag);
        }
        let pcm = matches!(tag, 1 | 3 | 6 | 7);
        playable = pcm || matches!(tag, 2 | 0x11 | 0x55);
        if pcm {
            media.bits = f.bits;
        }
        let data = data.unwrap_or(0);
        let wwise_samples = (tag == 0xFFFF && fmt.len() == 0x42)
            .then(|| long_u32(&fmt, 0x18))
            .flatten()
            .unwrap_or(0);
        if pcm && f.block > 0 {
            media.seconds = ratio(data / u64::from(f.block), f.rate.into());
        } else if samples.max(wwise_samples) > 0 && !xwma {
            media.seconds = ratio(samples.max(wwise_samples).into(), f.rate.into());
        } else {
            media.seconds = ratio(data, f.bytes_per_second.into());
            media.estimated = true;
        }
    }

    let out = if wwise {
        AssetInspection::new(
            AssetKind::Audio,
            "Wwise audio (WEM)",
            "application/octet-stream",
        )
    } else if xwma {
        AssetInspection::new(AssetKind::Audio, "xWMA audio", "application/octet-stream")
    } else {
        let name = if long { "RF64 WAV audio" } else { "WAV audio" };
        AssetInspection::new(AssetKind::Audio, name, "audio/wav").preview(
            if playable && !big_endian {
                AssetPreview::Audio
            } else {
                AssetPreview::None
            },
        )
    };
    let mut out = media.apply(out);
    out.fact("Loop", looped);
    if cues > 0 {
        out.fact("Cue points", cues.to_string());
    }
    out
}

/// Title, artist and album from a RIFF `LIST` chunk of type `INFO`.
fn list_info(src: &mut Source, list: &Chunk, tags: &mut Tags) {
    if src.read_at(list.body, 4).as_deref() != Some(b"INFO") {
        return;
    }
    let style = ChunkStyle {
        padded: true,
        ..ChunkStyle::default()
    };
    let end = list.body.saturating_add(list.size);
    for chunk in chunks(src, list.body.saturating_add(4), end, style) {
        let slot = match &chunk.id {
            b"INAM" => &mut tags.title,
            b"IART" => &mut tags.artist,
            b"IPRD" => &mut tags.album,
            _ => continue,
        };
        *slot = utf8(&chunk_bytes(src, &chunk, 1024));
    }
}

fn sound_font(src: &mut Source) -> AssetInspection {
    let mut out = AssetInspection::new(
        AssetKind::Audio,
        "SoundFont bank",
        "application/octet-stream",
    );
    let style = ChunkStyle {
        padded: true,
        ..ChunkStyle::default()
    };
    let end = src.len();
    let mut tags = Tags::default();
    let mut presets = None;
    for chunk in chunks(src, 12, end, style) {
        if chunk.id != *b"LIST" {
            continue;
        }
        list_info(src, &chunk, &mut tags);
        if src.read_at(chunk.body, 4).as_deref() == Some(b"pdta") {
            let inner_end = chunk.body.saturating_add(chunk.size);
            // Records are 38 bytes and the last one only marks the end.
            presets = chunks(src, chunk.body.saturating_add(4), inner_end, style)
                .iter()
                .find(|c| c.id == *b"phdr")
                .and_then(|c| (c.size / 38).checked_sub(1));
        }
    }
    out.fact("Title", tags.title);
    if let Some(n) = presets {
        out.fact("Presets", n.to_string());
    }
    out
}

fn fmod_bank(src: &mut Source) -> AssetInspection {
    let mut out = AssetInspection::new(AssetKind::Audio, "FMOD bank", "application/octet-stream");
    let style = ChunkStyle {
        padded: true,
        ..ChunkStyle::default()
    };
    let end = src.len();
    for chunk in chunks(src, 12, end, style) {
        if chunk.id != *b"SND " {
            continue;
        }
        // The sound bank inside is aligned to 32 bytes of the file.
        let start = chunk_bytes(src, &chunk, 64);
        if let Some(pad) = start.windows(4).position(|w| w == b"FSB5") {
            fsb5(src, chunk.body.saturating_add(pad as u64), &mut out);
            break;
        }
    }
    out
}

fn fmod_sound_bank(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let mut out = AssetInspection::new(
        AssetKind::Audio,
        "FMOD sound bank",
        "application/octet-stream",
    );
    if head.starts_with(b"FSB5") {
        if u32le(head, 4).is_some_and(|version| version > 1) {
            return None;
        }
        fsb5(src, 0, &mut out);
    } else if let Some(sounds) = u32le(head, 4).filter(|n| (1..=65_535).contains(n)) {
        out.fact("Sounds", sounds.to_string());
    }
    Some(out)
}

/// Sound count, codec and, when the bank was built with them, sound names.
fn fsb5(src: &mut Source, base: u64, out: &mut AssetInspection) {
    let Some(header) = src.read_at(base, 28) else {
        return;
    };
    let (Some(version), Some(sounds), Some(samples), Some(names), Some(codec)) = (
        u32le(&header, 4),
        u32le(&header, 8),
        u32le(&header, 12),
        u32le(&header, 16),
        u32le(&header, 24),
    ) else {
        return;
    };
    // Every sound has at least an eight-byte header, so a larger count is damage.
    if u64::from(sounds).saturating_mul(8) > u64::from(samples) {
        return;
    }
    out.fact("Sounds", sounds.to_string());
    out.fact(
        "Codec",
        match codec {
            1 => "8-bit PCM",
            2 => "16-bit PCM",
            3 => "24-bit PCM",
            4 => "32-bit PCM",
            5 => "Floating-point PCM",
            6 => "GameCube ADPCM",
            7 => "IMA ADPCM",
            8 => "VAG",
            9 => "HEVAG",
            10 => "XMA",
            11 => "MPEG audio",
            12 => "CELT",
            13 => "ATRAC9",
            14 => "xWMA",
            15 => "Vorbis",
            16 => "FADPCM",
            17 => "Opus",
            _ => "",
        },
    );
    let header_len: u64 = if version == 0 { 64 } else { 60 };
    let table_at = base
        .saturating_add(header_len)
        .saturating_add(samples.into());
    let table = src.read_up_to(
        table_at,
        usize::try_from(names)
            .unwrap_or(COUNT_BYTES)
            .min(COUNT_BYTES),
    );
    let shown = usize::try_from(sounds)
        .unwrap_or(MAX_ENTRIES)
        .min(MAX_ENTRIES);
    let entries: Vec<AssetEntry> = (0..shown)
        .map_while(|i| {
            let at = usize::try_from(u32le(&table, i * 4)?).ok()?;
            let name = super::clean_text(&utf8(part(&table, at, 256)));
            (!name.is_empty()).then_some(AssetEntry {
                name,
                size_bytes: None,
            })
        })
        .collect();
    if !entries.is_empty() {
        out.listing = Some(AssetListing {
            truncated: (entries.len() as u64) < u64::from(sounds),
            entries,
            total: Some(sounds.into()),
        });
    }
}

fn wwise_bank(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let size = u32le(head, 4)?;
    if size < 8 || u64::from(size).saturating_add(8) > src.len() {
        return None;
    }
    let mut out = AssetInspection::new(
        AssetKind::Audio,
        "Wwise sound bank",
        "application/octet-stream",
    );
    if let Some(version) = u32le(head, 8).filter(|v| (1..1000).contains(v)) {
        out.fact("Bank version", version.to_string());
    }
    if let Some(id) = u32le(head, 12) {
        out.fact("Bank ID", id.to_string());
    }
    let end = src.len();
    for chunk in chunks(src, 0, end, ChunkStyle::default()) {
        match &chunk.id {
            b"HIRC" => {
                let b = chunk_bytes(src, &chunk, 4);
                if let Some(n) = u32le(&b, 0) {
                    out.fact("Sound objects", n.to_string());
                }
            }
            b"DIDX" if out.listing.is_none() => {
                let total = chunk.size / 12;
                out.fact("Embedded sounds", total.to_string());
                let b = chunk_bytes(src, &chunk, MAX_ENTRIES * 12);
                let entries: Vec<AssetEntry> = b
                    .as_chunks::<12>()
                    .0
                    .iter()
                    .filter_map(|e| {
                        Some(AssetEntry {
                            name: format!("{}.wem", u32le(e, 0)?),
                            size_bytes: u32le(e, 8).map(u64::from),
                        })
                    })
                    .collect();
                out.listing = Some(AssetListing {
                    truncated: (entries.len() as u64) < total,
                    entries,
                    total: Some(total),
                });
            }
            _ => {}
        }
    }
    Some(out)
}

// --- AIFF, AU, CAF -----------------------------------------------------------

/// The 80-bit extended float AIFF keeps its sample rate in. Rates are whole
/// numbers well under 2^32, so the integer part is all of it.
fn extended_rate(b: &[u8], at: usize) -> Option<u32> {
    let exponent = u16be(b, at)?;
    let mantissa = u64be(b, at.checked_add(2)?)?;
    let shift = 63u32.checked_sub(u32::from(exponent).checked_sub(16_383)?)?;
    u32::try_from(mantissa.checked_shr(shift)?).ok()
}

fn aiff(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let name = match &four(head, 8)? {
        b"AIFF" => "AIFF audio",
        b"AIFC" => "AIFF-C audio",
        _ => return None,
    };
    let style = ChunkStyle {
        big_endian: true,
        padded: true,
        long_data: None,
    };
    let end = src.len();
    let mut media = Media::default();
    for chunk in chunks(src, 12, end, style) {
        match &chunk.id {
            b"COMM" => {
                let b = chunk_bytes(src, &chunk, 22);
                media.channels = u16be(&b, 0).unwrap_or(0).into();
                media.bits = u16be(&b, 6).unwrap_or(0).into();
                media.sample_rate = extended_rate(&b, 8).unwrap_or(0);
                // Samples in what the header counts as one frame: a packet, in
                // a compressed file, and not known for every codec.
                let mut unit = Some(1u64);
                if name == "AIFF-C audio" {
                    let code = four(&b, 18).unwrap_or_default();
                    media.audio_codec = match &code {
                        b"NONE" | b"twos" | b"sowt" | b"in24" | b"in32" | b"42ni" | b"23ni"
                        | b"raw " => "PCM".into(),
                        b"fl32" | b"FL32" | b"fl64" | b"FL64" => "Floating-point PCM".into(),
                        b"ulaw" | b"ULAW" => "µ-law".into(),
                        b"alaw" | b"ALAW" => "A-law".into(),
                        b"ima4" => {
                            unit = Some(64);
                            "IMA ADPCM".into()
                        }
                        _ => {
                            unit = None;
                            fourcc_text(code)
                        }
                    };
                }
                media.seconds = u32be(&b, 2).zip(unit).and_then(|(n, unit)| {
                    ratio(u64::from(n).saturating_mul(unit), media.sample_rate.into())
                });
            }
            b"NAME" => media.tags.title = utf8(&chunk_bytes(src, &chunk, 1024)),
            b"AUTH" => media.tags.artist = utf8(&chunk_bytes(src, &chunk, 1024)),
            _ => {}
        }
    }
    Some(media.apply(
        AssetInspection::new(AssetKind::Audio, name, "audio/aiff").preview(AssetPreview::Audio),
    ))
}

fn au(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let (data_at, stated) = (u64::from(u32be(head, 4)?), u32be(head, 8)?);
    let (encoding, rate, channels) = (u32be(head, 12)?, u32be(head, 16)?, u32be(head, 20)?);
    if data_at < 24 || data_at > src.len() || encoding == 0 || encoding > 64 {
        return None;
    }
    let (codec, bits) = match encoding {
        1 => ("µ-law", 8),
        2 => ("PCM", 8),
        3 => ("PCM", 16),
        4 => ("PCM", 24),
        5 => ("PCM", 32),
        6 => ("Floating-point PCM", 32),
        7 => ("Floating-point PCM", 64),
        27 => ("A-law", 8),
        _ => ("", 0u32),
    };
    // The length field may be all ones, meaning "until the end of the file".
    let data = u64::from(stated).min(src.len().saturating_sub(data_at));
    let per_second = u64::from(rate)
        .saturating_mul(channels.into())
        .saturating_mul(u64::from(bits) / 8);
    let media = Media {
        seconds: ratio(data, per_second),
        audio_codec: codec.into(),
        sample_rate: rate,
        channels,
        bits,
        ..Media::default()
    };
    Some(media.apply(AssetInspection::new(
        AssetKind::Audio,
        "AU audio",
        "audio/basic",
    )))
}

fn caf(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if u16be(head, 4)? != 1 {
        return None;
    }
    let mut media = Media::default();
    let (mut rate, mut packet_bytes, mut packet_frames) = (0.0f64, 0, 0);
    let (mut data, mut frames) = (None, None);
    let mut at = 8u64;
    for _ in 0..MAX_CHUNKS {
        let Some(header) = src.read_at(at, 12) else {
            break;
        };
        let (Some(id), Some(size)) = (four(&header, 0), u64be(&header, 4)) else {
            break;
        };
        let body = at.saturating_add(12);
        // Minus one means the rest of the file.
        let size = size.min(src.len().saturating_sub(body));
        match &id {
            b"desc" => {
                let b = src.read_up_to(body, 32);
                rate = u64be(&b, 0).map(f64::from_bits).unwrap_or(0.0);
                packet_bytes = u32be(&b, 16).unwrap_or(0);
                packet_frames = u32be(&b, 20).unwrap_or(0);
                media.channels = u32be(&b, 24).unwrap_or(0);
                media.bits = u32be(&b, 28).unwrap_or(0);
                media.audio_codec = match four(&b, 8) {
                    Some(code) => match &code {
                        b"lpcm" => "PCM".into(),
                        b"aac " | b"aach" | b"aacp" => "AAC".into(),
                        b"alac" => "Apple Lossless".into(),
                        b"ima4" => "IMA ADPCM".into(),
                        b"ulaw" => "µ-law".into(),
                        b"alaw" => "A-law".into(),
                        b".mp3" => "MP3".into(),
                        b"opus" => "Opus".into(),
                        _ => fourcc_text(code),
                    },
                    None => String::new(),
                };
            }
            // Four bytes of edit count come before the samples.
            b"data" => data = size.checked_sub(4),
            b"pakt" => frames = u64be(&src.read_up_to(body, 16), 8),
            _ => {}
        }
        at = body.saturating_add(size);
    }
    if rate.is_finite() && (1.0..=10_000_000.0).contains(&rate) {
        media.sample_rate = rate.round() as u32;
        let counted = data
            .filter(|_| packet_bytes > 0 && packet_frames > 0)
            .map(|n| (n / u64::from(packet_bytes)).saturating_mul(packet_frames.into()));
        media.seconds = counted.or(frames).map(|n| n as f64 / rate);
    }
    Some(media.apply(AssetInspection::new(
        AssetKind::Audio,
        "Core Audio file",
        "audio/x-caf",
    )))
}

// --- FLAC and Ogg ------------------------------------------------------------

/// Reads a STREAMINFO body.
fn stream_info(b: &[u8], media: &mut Media) {
    let Some(packed) = u64be(b, 10) else {
        return;
    };
    media.sample_rate = u32::try_from(packed >> 44).unwrap_or(0);
    if media.sample_rate == 0 {
        return;
    }
    media.channels = ((packed >> 41) & 7) as u32 + 1;
    media.bits = ((packed >> 36) & 31) as u32 + 1;
    media.seconds = ratio(packed & 0xF_FFFF_FFFF, media.sample_rate.into());
}

/// `base` is where `fLaC` stands, which an ID3 tag can push from the start.
fn flac(src: &mut Source, base: u64) -> AssetInspection {
    let mut media = Media::default();
    let mut at = base.saturating_add(4);
    for _ in 0..128 {
        let Some(header) = src.read_at(at, 4).and_then(|b| u32be(&b, 0)) else {
            break;
        };
        let (kind, size) = ((header >> 24) & 0x7F, header & 0xFF_FFFF);
        let body = at.saturating_add(4);
        let n = usize::try_from(size).unwrap_or(0).min(TAG_BYTES);
        match kind {
            0 => stream_info(&src.read_up_to(body, n), &mut media),
            4 => media.tags = vorbis_comments(&src.read_up_to(body, n)),
            _ => {}
        }
        if header >> 31 == 1 {
            break;
        }
        at = body.saturating_add(size.into());
    }
    media.apply(
        AssetInspection::new(AssetKind::Audio, "FLAC audio", "audio/flac")
            .preview(AssetPreview::Audio),
    )
}

struct OggPage {
    first: bool,
    serial: u32,
    /// Segment lengths; one under 255 ends a packet.
    lacing: Vec<u8>,
    body: u64,
    size: usize,
}

fn ogg_page(src: &mut Source, at: u64) -> Option<OggPage> {
    let header = src.read_at(at, 27)?;
    if !header.starts_with(b"OggS\0") {
        return None;
    }
    let segments = usize::from(*header.get(26)?);
    let lacing = src.read_at(at.checked_add(27)?, segments)?;
    Some(OggPage {
        first: header.get(5)? & 2 != 0,
        serial: u32le(&header, 14)?,
        size: lacing.iter().map(|n| usize::from(*n)).sum(),
        body: at.checked_add(27)?.checked_add(segments as u64)?,
        lacing,
    })
}

/// The packet after a stream's first page: its comments, in every codec here.
fn ogg_second_packet(src: &mut Source, mut at: u64, serial: u32) -> Vec<u8> {
    let mut packet = Vec::new();
    for _ in 0..64 {
        let Some(page) = ogg_page(src, at) else {
            break;
        };
        at = page.body.saturating_add(page.size as u64);
        if page.serial != serial || page.first {
            continue;
        }
        let mut n = 0usize;
        let mut ended = false;
        for lace in &page.lacing {
            n = n.saturating_add((*lace).into());
            if *lace < 255 {
                ended = true;
                break;
            }
        }
        packet.extend(src.read_up_to(page.body, n));
        if ended || packet.len() >= TAG_BYTES {
            break;
        }
    }
    packet
}

/// The position of a stream's last page, from the end of the file only: the
/// pages between are never read.
fn ogg_last_granule(src: &mut Source, serial: u32) -> Option<u64> {
    // Two of the largest pages, so another stream's last page does not hide
    // this one's.
    const TAIL: usize = 2 * 65_307;
    let tail = src.read_up_to(src.len().saturating_sub(TAIL as u64), TAIL);
    (0..tail.len()).rev().find_map(|at| {
        let page = part(&tail, at, 27);
        if !page.starts_with(b"OggS\0") || u32le(page, 14)? != serial {
            return None;
        }
        // All ones: no packet ends on this page.
        u64le(page, 6).filter(|granule| *granule != u64::MAX)
    })
}

fn ogg(src: &mut Source, ext: &str) -> AssetInspection {
    let mut media = Media::default();
    let mut audio = None;
    let mut video = None;
    let mut at = 0u64;
    for _ in 0..16 {
        let Some(page) = ogg_page(src, at).filter(|page| page.first) else {
            break;
        };
        let b = src.read_up_to(page.body, page.size.min(256));
        if audio.is_none() {
            // Name, decodable by a WebView, samples a second of the granule
            // clock, samples to drop from the start, bytes before the comments.
            audio = ogg_audio(&b, &mut media).map(|info| (page.serial, info));
        }
        if video.is_none() && b.starts_with(b"\x80theora") {
            video = Some(page.serial);
            theora(&b, &mut media);
            let shift = u16be(&b, 40).map_or(0, |bits| u32::from(bits >> 5) & 31);
            if let (Some(granule), Some(rate)) =
                (ogg_last_granule(src, page.serial), media.frame_rate)
            {
                let frames = (granule >> shift).saturating_add(granule & ((1 << shift) - 1));
                media.seconds = Some(frames as f64 / rate);
            }
        }
        at = page.body.saturating_add(page.size as u64);
    }
    let mut name = "";
    let mut playable = false;
    if let Some((serial, info)) = audio {
        name = info.name;
        playable = info.playable;
        if video.is_none() && info.clock > 0 {
            media.seconds = ogg_last_granule(src, serial)
                .and_then(|granule| granule.checked_sub(info.skip))
                .and_then(|samples| ratio(samples, info.clock.into()));
        }
        let mut comments = ogg_second_packet(src, at, serial);
        // A FLAC block sets its top bit when it is the last before the sound.
        if let Some(first) = comments.first_mut().filter(|_| info.name == "FLAC") {
            *first &= 0x7F;
        }
        if comments.starts_with(info.comment_mark) {
            media.tags = vorbis_comments(part(&comments, info.comment_at, TAG_BYTES));
        }
    }
    if video.is_some() {
        media.video_codec = "Theora".into();
        media.audio_codec = name.into();
        return media.apply(
            AssetInspection::new(AssetKind::Video, "Ogg Theora video", "video/ogg")
                .preview(AssetPreview::Video),
        );
    }
    let format = match name {
        "Vorbis" => "Ogg Vorbis audio",
        "Opus" => "Ogg Opus audio",
        "FLAC" => "Ogg FLAC audio",
        "Speex" => "Ogg Speex audio",
        _ if ext == "ogv" => {
            return AssetInspection::new(AssetKind::Video, "Ogg media", "application/ogg")
        }
        _ => return AssetInspection::new(AssetKind::Audio, "Ogg media", "application/ogg"),
    };
    media.apply(
        AssetInspection::new(AssetKind::Audio, format, "audio/ogg").preview(if playable {
            AssetPreview::Audio
        } else {
            AssetPreview::None
        }),
    )
}

struct OggAudio {
    name: &'static str,
    /// Whether the common WebViews carry a decoder.
    playable: bool,
    /// Granules a second.
    clock: u32,
    /// Granules before the first audible sample.
    skip: u64,
    /// How the comment packet starts, and where the comments start in it.
    comment_mark: &'static [u8],
    comment_at: usize,
}

fn ogg_audio(b: &[u8], media: &mut Media) -> Option<OggAudio> {
    if b.starts_with(b"\x01vorbis") {
        media.channels = b.get(11).copied().unwrap_or(0).into();
        media.sample_rate = u32le(b, 12).unwrap_or(0);
        Some(OggAudio {
            name: "Vorbis",
            playable: true,
            clock: media.sample_rate,
            skip: 0,
            comment_mark: b"\x03vorbis",
            comment_at: 7,
        })
    } else if b.starts_with(b"OpusHead") {
        media.channels = b.get(9).copied().unwrap_or(0).into();
        // Opus always decodes at, and counts in, 48 kHz.
        media.sample_rate = 48_000;
        Some(OggAudio {
            name: "Opus",
            playable: true,
            clock: 48_000,
            skip: u16le(b, 10).unwrap_or(0).into(),
            comment_mark: b"OpusTags",
            comment_at: 8,
        })
    } else if b.starts_with(b"\x7fFLAC") {
        stream_info(part(b, 17, 34), media);
        Some(OggAudio {
            name: "FLAC",
            playable: true,
            clock: media.sample_rate,
            skip: 0,
            comment_mark: b"\x04",
            comment_at: 4,
        })
    } else if b.starts_with(b"Speex   ") {
        media.sample_rate = u32le(b, 36).unwrap_or(0);
        media.channels = u32le(b, 48).filter(|n| *n <= 2).unwrap_or(0);
        Some(OggAudio {
            name: "Speex",
            playable: false,
            clock: media.sample_rate,
            skip: 0,
            comment_mark: b"",
            comment_at: 0,
        })
    } else {
        None
    }
}

/// Size and frame rate from a Theora identification header.
fn theora(b: &[u8], media: &mut Media) {
    let three = |at: usize| u32be(b, at).map(|n| n >> 8);
    media.dimensions = three(14).zip(three(17));
    media.frame_rate = u32be(b, 22)
        .zip(u32be(b, 26))
        .and_then(|(n, d)| ratio(n.into(), d.into()))
        .filter(|rate| *rate > 0.0);
}

// --- MP3 and AAC, which have no signature ------------------------------------

struct Mp3Frame {
    layer: u32,
    rate: u32,
    kbps: u32,
    len: usize,
    samples: u32,
    mono: bool,
    /// The header bits that cannot change inside one stream.
    identity: u32,
}

fn mp3_frame(b: &[u8], at: usize) -> Option<Mp3Frame> {
    const V1_L2: [u16; 14] = [
        32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ];
    const V1_L3: [u16; 14] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const V2: [u16; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let h = u32be(b, at)?;
    if h >> 21 != 0x7FF || h & 3 == 2 {
        return None;
    }
    let version = (h >> 19) & 3;
    let layer = match (h >> 17) & 3 {
        1 => 3,
        2 => 2,
        _ => return None,
    };
    let rates: [u32; 3] = match version {
        3 => [44_100, 48_000, 32_000],
        2 => [22_050, 24_000, 16_000],
        0 => [11_025, 12_000, 8_000],
        _ => return None,
    };
    let table = match (version, layer) {
        (3, 2) => V1_L2,
        (3, _) => V1_L3,
        _ => V2,
    };
    let kbps = u32::from(*table.get(usize::try_from((h >> 12) & 15).ok()?.checked_sub(1)?)?);
    let rate = *rates.get(usize::try_from((h >> 10) & 3).ok()?)?;
    let samples = if version != 3 && layer == 3 {
        576
    } else {
        1152
    };
    let len = samples / 8 * kbps * 1000 / rate + ((h >> 9) & 1);
    Some(Mp3Frame {
        layer,
        rate,
        kbps,
        len: usize::try_from(len).ok()?,
        samples,
        mono: (h >> 6) & 3 == 3,
        identity: h & 0xFFFE_0C00,
    })
}

struct Mp3Run {
    first: Mp3Frame,
    /// The bitrate after the first frame, which may be a header frame; nothing
    /// when it changes, since then no one value describes the stream.
    kbps: Option<u32>,
}

/// Frames that follow one another from `at`, at least `need` of them. A stream
/// too short for that passes with two when they end exactly where it does.
fn mp3_run(b: &[u8], at: usize, need: usize, to_end: bool) -> Option<Mp3Run> {
    let first = mp3_frame(b, at)?;
    let mut next = at.checked_add(first.len)?;
    let mut count = 1usize;
    let mut kbps = None;
    let mut constant = true;
    while count < 64 {
        let Some(frame) = mp3_frame(b, next).filter(|f| f.identity == first.identity) else {
            break;
        };
        constant &= *kbps.get_or_insert(frame.kbps) == frame.kbps;
        next = next.checked_add(frame.len)?;
        count += 1;
    }
    let ended = to_end && (next == b.len() || part(b, next, 3) == b"TAG");
    (count >= need || (ended && count >= 2)).then_some(Mp3Run {
        first,
        kbps: kbps.filter(|_| constant),
    })
}

/// Whether the stream keeps `kbps` all the way, by a few frames from places
/// spread over it. A recording that opens with silence can hold one low bitrate
/// for longer than any run read at the start.
fn mp3_keeps_bitrate(src: &mut Source, run: &Mp3Run, kbps: u32, start: u64, end: u64) -> bool {
    const PLACES: u64 = 8;
    const PLACE: usize = 16 * 1024;
    let span = end.saturating_sub(start).saturating_sub(PLACE as u64);
    (1..=PLACES).all(|i| {
        let b = src.read_up_to(start.saturating_add(span / PLACES * i), PLACE);
        let found = (0..b.len())
            .filter(|at| b.get(*at) == Some(&0xFF))
            .filter_map(|at| mp3_run(&b, at, 3, false))
            .find(|found| found.first.identity == run.first.identity);
        // No frames here says nothing about the bitrate.
        found.is_none_or(|found| found.first.kbps == kbps && found.kbps == Some(kbps))
    })
}

fn mpeg_audio(src: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    const WINDOW: usize = 64 * 1024;
    let mut tags = Tags::default();
    let mut base = 0u64;
    // Some taggers put a second tag after the first.
    for _ in 0..4 {
        let Some(end) = id3(src, base, &mut tags) else {
            break;
        };
        base = end;
    }
    let tagged = base > 0;
    let named = matches!(ext, "mp3" | "mp2" | "mpga" | "mpa");
    // Two set bytes are the least any unmarked stream here starts with.
    if !tagged && !named && !(head.first() == Some(&0xFF) && head.get(1)? & 0xE0 == 0xE0) {
        return None;
    }
    let window = src.read_up_to(base, WINDOW);
    if tagged && window.starts_with(b"fLaC") {
        return Some(flac(src, base));
    }
    if let Some(out) = adts(src, base, &window) {
        return Some(out);
    }
    let to_end = base.saturating_add(window.len() as u64) >= src.len();
    // Without a tag or a name to go by, the first byte must start a longer run.
    let (reach, need) = match (tagged, named) {
        (true, _) => (window.len(), 2),
        (_, true) => (window.len().min(4096), 3),
        _ => (1, 4),
    };
    let found = (0..reach)
        .filter(|at| window.get(*at) == Some(&0xFF))
        .find_map(|at| mp3_run(&window, at, need, to_end).map(|run| (at, run)));
    let Some((at, run)) = found else {
        // The tag is certain and what it tags is not.
        return tagged.then(|| {
            let media = Media {
                tags,
                ..Media::default()
            };
            media.apply(AssetInspection::new(
                AssetKind::Audio,
                "Audio with an ID3 tag",
                "application/octet-stream",
            ))
        });
    };

    let mut media = Media {
        sample_rate: run.first.rate,
        channels: if run.first.mono { 1 } else { 2 },
        ..Media::default()
    };
    let start = base.saturating_add(at as u64);
    let mut end = src.len();
    if let Some(old) = end
        .checked_sub(128)
        .filter(|old| *old > start)
        .and_then(|old| src.read_at(old, 128))
        .filter(|b| b.starts_with(b"TAG"))
    {
        end = end.saturating_sub(128);
        if tags.title.is_empty() && tags.artist.is_empty() && tags.album.is_empty() {
            tags = Tags {
                title: latin1(part(&old, 3, 30)),
                artist: latin1(part(&old, 33, 30)),
                album: latin1(part(&old, 63, 30)),
            };
        }
    }
    let audio_bytes = end.saturating_sub(start);
    // The first frame may be a header frame, with a bitrate of its own.
    let sound = start.saturating_add(run.first.len as u64);
    let kbps = run
        .kbps
        .filter(|kbps| mp3_keeps_bitrate(src, &run, *kbps, sound, end));
    if let Some(samples) = mp3_counted_samples(part(&window, at, run.first.len), &run.first) {
        media.seconds = ratio(samples, run.first.rate.into());
        media.bitrate = match kbps {
            Some(kbps) => format!("{kbps} kbps"),
            None => media
                .seconds
                .filter(|s| *s > 0.0)
                .map(|s| format!("{:.0} kbps average", audio_bytes as f64 * 8.0 / s / 1000.0))
                .unwrap_or_default(),
        };
    } else if let Some(kbps) = kbps {
        media.seconds = ratio(audio_bytes, u64::from(kbps) * 125);
        media.estimated = true;
        media.bitrate = format!("{kbps} kbps");
    }
    media.tags = tags;
    let out = if run.first.layer == 2 {
        AssetInspection::new(AssetKind::Audio, "MP2 audio", "audio/mpeg")
    } else {
        AssetInspection::new(AssetKind::Audio, "MP3 audio", "audio/mpeg")
            .preview(AssetPreview::Audio)
    };
    Some(media.apply(out))
}

/// Samples in the stream, from the header an encoder leaves in the first frame.
fn mp3_counted_samples(frame: &[u8], info: &Mp3Frame) -> Option<u64> {
    let side = match (info.samples, info.mono) {
        (1152, false) => 36,
        (1152, true) | (_, false) => 21,
        _ => 13,
    };
    let xing = part(frame, side, 200);
    if xing.starts_with(b"Xing") || xing.starts_with(b"Info") {
        let flags = u32be(xing, 4)?;
        let frames = u32be(xing, 8).filter(|n| flags & 1 != 0 && *n > 0)?;
        let mut samples = u64::from(frames).checked_mul(info.samples.into())?;
        // The encoder's own delay and padding are not part of the recording.
        if flags & 15 == 15 && matches!(part(xing, 120, 3), b"LAM" | b"Lav") {
            let packed = u32be(xing, 141)? >> 8;
            samples = samples.checked_sub(u64::from(packed >> 12) + u64::from(packed & 0xFFF))?;
        }
        return Some(samples);
    }
    let vbri = part(frame, 36, 18);
    if vbri.starts_with(b"VBRI") {
        let frames = u32be(vbri, 14).filter(|n| *n > 0)?;
        return u64::from(frames).checked_mul(info.samples.into());
    }
    None
}

/// Four seven-bit bytes, so that a size never looks like a frame.
fn synchsafe(b: &[u8], at: usize) -> Option<u32> {
    let n = u32be(b, at)?;
    (n & 0x8080_8080 == 0).then_some({
        (n & 0x7F) | (n >> 8 & 0x7F) << 7 | (n >> 16 & 0x7F) << 14 | (n >> 24 & 0x7F) << 21
    })
}

/// Reads an ID3v2 tag at `base` and answers where it ends.
fn id3(src: &mut Source, base: u64, tags: &mut Tags) -> Option<u64> {
    let header = src.read_at(base, 10)?;
    let (version, flags) = (*header.get(3)?, *header.get(5)?);
    if !header.starts_with(b"ID3") || !(2..=4).contains(&version) || flags & 0x0F != 0 {
        return None;
    }
    let body = base.checked_add(10)?;
    let end = body.checked_add(synchsafe(&header, 6)?.into())?;
    let after = end.checked_add(if version == 4 && flags & 0x10 != 0 {
        10
    } else {
        0
    })?;
    if after > src.len() {
        return None;
    }
    let unsynced = flags & 0x80 != 0;
    let mut at = body;
    if version > 2 && flags & 0x40 != 0 {
        let size = src.read_up_to(body, 4);
        // Version 4 counts the size field itself; version 3 does not.
        let skip = if version == 4 {
            synchsafe(&size, 0)
        } else {
            u32be(&size, 0).and_then(|n| n.checked_add(4))
        };
        at = at.saturating_add(skip?.into());
    }
    let header_len = if version == 2 { 6 } else { 10 };
    for _ in 0..MAX_CHUNKS {
        if at >= end {
            break;
        }
        let Some(frame) = src.read_at(at, header_len) else {
            break;
        };
        let size = match version {
            2 => u32be(&frame, 2).map(|n| n & 0xFF_FFFF),
            3 => u32be(&frame, 4),
            _ => synchsafe(&frame, 4),
        };
        let Some(size) = size.filter(|n| *n > 0) else {
            break;
        };
        let text_at = at.saturating_add(header_len as u64);
        at = text_at.saturating_add(size.into());
        if at > end {
            break;
        }
        let id = part(&frame, 0, if version == 2 { 3 } else { 4 });
        let slot = match id {
            b"TIT2" | b"TT2" => &mut tags.title,
            b"TPE1" | b"TP1" => &mut tags.artist,
            b"TALB" | b"TAL" => &mut tags.album,
            _ => continue,
        };
        // Compressed or encrypted frames, and those with extra bytes in front.
        let format = frame.get(9).copied().unwrap_or(0);
        if !slot.is_empty() || (version == 3 && format & 0xE0 != 0) || format & 0x4C != 0 {
            continue;
        }
        let mut text = src.read_up_to(text_at, usize::try_from(size).unwrap_or(0).min(1024));
        if format & 1 != 0 && version == 4 {
            text = part(&text, 4, 1024).to_vec();
        }
        if unsynced || (version == 4 && format & 2 != 0) {
            let mut last = 0;
            text.retain(|c| {
                let keep = !(last == 0xFF && *c == 0);
                last = *c;
                keep
            });
        }
        *slot = id3_text(&text);
    }
    Some(after)
}

fn id3_text(b: &[u8]) -> String {
    let text = part(b, 1, b.len());
    match b.first() {
        Some(0) => latin1(text),
        Some(1) if text.starts_with(&[0xFE, 0xFF]) => utf16(part(text, 2, text.len()), true),
        Some(1) if text.starts_with(&[0xFF, 0xFE]) => utf16(part(text, 2, text.len()), false),
        Some(2) => utf16(text, true),
        Some(3) => utf8(text),
        _ => String::new(),
    }
}

/// Rates by the index AAC headers use; [`super::video`] reads it in MP4 too.
pub(super) fn aac_rate(index: u32) -> Option<u32> {
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    RATES.get(usize::try_from(index).ok()?).copied()
}

/// Channels by the same headers' three- or four-bit configuration.
pub(super) fn aac_channels(config: u32) -> u32 {
    match config {
        1..=6 => config,
        7 => 8,
        _ => 0,
    }
}

/// Length in bytes and in 1024-sample blocks of the ADTS frame at `at`, with
/// the header bits that stay the same through a stream.
fn adts_frame(b: &[u8], at: usize) -> Option<(usize, u64, u32)> {
    let h = u32be(b, at)?;
    let rest = u32be(b, at.checked_add(3)?)?;
    let len = usize::try_from((rest >> 13) & 0x1FFF).ok()?;
    if h >> 20 != 0xFFF || (h >> 17) & 3 != 0 || len < 8 || aac_rate((h >> 10) & 15).is_none() {
        return None;
    }
    Some((len, u64::from(rest & 3), h & 0xFFFF_FDC0))
}

fn adts(src: &mut Source, base: u64, window: &[u8]) -> Option<AssetInspection> {
    let (_, _, identity) = adts_frame(window, 0)?;
    let bytes = src.read_up_to(base, COUNT_BYTES);
    let bytes = if bytes.is_empty() { window } else { &bytes };
    let (mut at, mut frames, mut blocks) = (0usize, 0u64, 0u64);
    while let Some((len, extra, _)) = adts_frame(bytes, at).filter(|f| f.2 == identity) {
        // Only a frame that is all there counts.
        let Some(next) = at.checked_add(len).filter(|next| *next <= bytes.len()) else {
            break;
        };
        at = next;
        frames += 1;
        blocks += extra + 1;
    }
    if frames < 4 {
        return None;
    }
    let rate = aac_rate((identity >> 10) & 15)?;
    let seconds = blocks as f64 * 1024.0 / f64::from(rate);
    let all = src.len().saturating_sub(base);
    let whole = bytes.len() as u64 >= all;
    let media = Media {
        // Frames vary in size, so past what was counted this is an average.
        seconds: Some(if whole {
            seconds
        } else {
            seconds * (all as f64 / at as f64)
        }),
        estimated: !whole,
        sample_rate: rate,
        channels: aac_channels((identity >> 6) & 7),
        ..Media::default()
    };
    Some(
        media.apply(
            AssetInspection::new(AssetKind::Audio, "AAC audio", "audio/aac")
                .preview(AssetPreview::Audio),
        ),
    )
}

fn amr(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    // Bytes after each frame's own header byte, by frame type.
    const NARROW: [u8; 9] = [12, 13, 15, 17, 19, 20, 26, 31, 5];
    const WIDE: [u8; 10] = [17, 23, 32, 36, 40, 46, 50, 58, 60, 5];
    let (name, mime, rate, start, sizes): (_, _, _, usize, &[u8]) =
        if head.starts_with(b"#!AMR-WB\n") {
            ("AMR-WB audio", "audio/amr-wb", 16_000, 9, &WIDE)
        } else if head.starts_with(b"#!AMR\n") {
            ("AMR audio", "audio/amr", 8_000, 6, &NARROW)
        } else {
            return None;
        };
    let mut media = Media {
        sample_rate: rate,
        channels: 1,
        ..Media::default()
    };
    if src.len() <= COUNT_BYTES as u64 {
        let bytes = src.read_up_to(0, COUNT_BYTES);
        let (mut at, mut frames) = (start, 0u32);
        while let Some(header) = bytes.get(at) {
            let kind = usize::from(header >> 3 & 15);
            let size = match sizes.get(kind) {
                Some(size) => usize::from(*size),
                None if kind >= 14 => 0,
                None => break,
            };
            at = at.saturating_add(size).saturating_add(1);
            frames += 1;
        }
        // Stopping anywhere but the end means the count is not the whole file.
        if at == bytes.len() {
            media.seconds = Some(f64::from(frames) * 0.02);
        }
    }
    Some(media.apply(AssetInspection::new(AssetKind::Audio, name, mime)))
}

// --- MIDI and tracker modules --------------------------------------------------

fn midi(head: &[u8]) -> Option<AssetInspection> {
    let (size, kind, tracks, division) = (
        u32be(head, 4)?,
        u16be(head, 8)?,
        u16be(head, 10)?,
        u16be(head, 12)?,
    );
    if size < 6 || kind > 2 {
        return None;
    }
    let mut out = AssetInspection::new(AssetKind::Audio, "MIDI sequence", "audio/midi");
    out.fact("Tracks", tracks.to_string());
    out.fact(
        "MIDI format",
        match kind {
            0 => "0 (single track)",
            1 => "1 (simultaneous tracks)",
            _ => "2 (independent tracks)",
        },
    );
    if division & 0x8000 == 0 {
        out.fact("Tempo division", format!("{division} ticks per beat"));
    } else {
        let [frames, ticks] = division.to_be_bytes();
        let frames = match i8::from_be_bytes([frames]).unsigned_abs() {
            29 => "29.97".to_string(),
            n => n.to_string(),
        };
        out.fact(
            "Tempo division",
            format!("{frames} frames per second, {ticks} ticks per frame"),
        );
    }
    Some(out)
}

fn module(format: &str, mime: &str, title: &[u8]) -> AssetInspection {
    let mut out = AssetInspection::new(AssetKind::Audio, format, mime);
    out.fact("Title", latin1(title));
    out
}

/// Adds the counts a module header states, leaving out any it does not reach.
fn module_counts(out: &mut AssetInspection, counts: &[(&str, Option<usize>)]) {
    for (label, count) in counts {
        if let Some(count) = count {
            out.fact(label, count.to_string());
        }
    }
}

fn fast_tracker(b: &[u8]) -> AssetInspection {
    let mut out = module("FastTracker 2 module", "audio/x-xm", part(b, 17, 20));
    let count = |at| u16le(b, at).map(usize::from);
    module_counts(
        &mut out,
        &[
            ("Channels", count(68).filter(|n| (1..=128).contains(n))),
            ("Patterns", count(70)),
            ("Instruments", count(72)),
            ("Tempo", count(78)),
        ],
    );
    if let Some(tempo) = out.facts.iter_mut().find(|fact| fact.label == "Tempo") {
        tempo.value.push_str(" BPM");
    }
    out.fact("Made with", latin1(part(b, 38, 20)));
    out
}

fn impulse_tracker(b: &[u8]) -> AssetInspection {
    let mut out = module("Impulse Tracker module", "audio/x-it", part(b, 4, 26));
    let count = |at| u16le(b, at).map(usize::from);
    let channels = b
        .get(64..128)
        .map(|pans| pans.iter().filter(|pan| **pan < 128).count());
    module_counts(
        &mut out,
        &[
            // All 64 open is how the tracker saves a song that never set them.
            ("Channels", channels.filter(|n| (1..64).contains(n))),
            ("Patterns", count(38)),
            ("Instruments", count(34)),
            ("Samples", count(36)),
        ],
    );
    out
}

fn scream_tracker(b: &[u8]) -> Option<AssetInspection> {
    if four(b, 44)? != *b"SCRM" || b.get(28) != Some(&0x1A) || b.get(29) != Some(&16) {
        return None;
    }
    let mut out = module("Scream Tracker 3 module", "audio/x-s3m", part(b, 0, 28));
    let count = |at| u16le(b, at).map(usize::from);
    let channels = b
        .get(64..96)
        .map(|set| set.iter().filter(|c| **c < 128).count());
    module_counts(
        &mut out,
        &[
            ("Channels", channels),
            ("Patterns", count(36)),
            ("Instruments", count(34)),
        ],
    );
    Some(out)
}

/// The tag is four bytes deep in the file with nothing at the start, so every
/// sample header has to hold values a module can have as well.
fn pro_tracker(b: &[u8]) -> Option<AssetInspection> {
    let tag = four(b, 1080)?;
    let digit = |c: u8| {
        char::from(c)
            .to_digit(10)
            .and_then(|n| usize::try_from(n).ok())
    };
    let channels = match &tag {
        b"M.K." | b"M!K!" | b"M&K!" | b"N.T." | b"FLT4" => 4,
        b"FLT8" | b"OCTA" | b"CD81" => 8,
        [n, b'C', b'H', b'N'] => digit(*n)?,
        [tens, ones, b'C', b'H' | b'N'] => digit(*tens)? * 10 + digit(*ones)?,
        _ => return None,
    };
    let length = usize::from(*b.get(950)?);
    let sane = b
        .get(20..950)?
        .as_chunks::<30>()
        .0
        .iter()
        .all(|s| matches!((s.get(24), s.get(25)), (Some(0..=15), Some(0..=64))));
    if channels == 0 || !(1..=128).contains(&length) || !sane {
        return None;
    }
    let order = b.get(952..1080)?;
    if order.iter().any(|pattern| *pattern > 127) {
        return None;
    }
    let mut out = module("ProTracker module", "audio/x-mod", part(b, 0, 20));
    let patterns = order.iter().max().map(|n| usize::from(*n) + 1);
    module_counts(
        &mut out,
        &[
            ("Channels", Some(channels)),
            ("Patterns", patterns),
            ("Song length", Some(length)),
        ],
    );
    Some(out)
}

/// Fixture helpers the video tests use as well.
#[cfg(test)]
pub(super) mod testkit {
    use super::*;

    pub type Family = fn(&mut Source, &str) -> Option<AssetInspection>;

    pub fn look(family: Family, bytes: &[u8], ext: &str) -> Option<AssetInspection> {
        let mut cursor = std::io::Cursor::new(bytes);
        let mut source = Source::new(&mut cursor).unwrap();
        family(&mut source, ext)
    }

    /// The facts as `label: value`, which reads better in a failure than structs.
    pub fn facts(found: &AssetInspection) -> Vec<String> {
        found
            .facts
            .iter()
            .map(|f| format!("{}: {}", f.label, f.value))
            .collect()
    }

    /// Every truncation, then single-byte damage at spread-out places.
    pub fn torture(family: Family, bytes: &[u8], ext: &str) {
        for end in 0..bytes.len() {
            look(family, &bytes[..end], ext);
        }
        let mut damaged = bytes.to_vec();
        let mut seed = 0x9E37_79B9u32;
        for round in 0..600usize {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            // Headers are at the front, so half of the damage goes there.
            let span = if round % 2 == 0 {
                bytes.len()
            } else {
                bytes.len().min(160)
            };
            let at = (seed >> 8) as usize % span;
            let value = [0x00, 0xFF, 0x7F, 0x80, (seed & 0xFF) as u8][round % 5];
            let kept = std::mem::replace(&mut damaged[at], value);
            look(family, &damaged, ext);
            damaged[at] = kept;
        }
    }

    pub fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    pub fn riff_file(form: &[u8; 4], chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut body = form.to_vec();
        body.extend(chunks.concat());
        chunk(b"RIFF", &body)
    }

    pub fn wave_header(tag: u16, channels: u16, rate: u32, block: u16, bits: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(tag.to_le_bytes());
        out.extend(channels.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend((rate * u32::from(block)).to_le_bytes());
        out.extend(block.to_le_bytes());
        out.extend(bits.to_le_bytes());
        out
    }

    pub fn ogg_bytes(first: bool, serial: u32, granule: u64, packet: &[u8]) -> Vec<u8> {
        let mut out = b"OggS\0".to_vec();
        out.push(if first { 2 } else { 0 });
        out.extend(granule.to_le_bytes());
        out.extend(serial.to_le_bytes());
        out.extend([0; 8]);
        let mut lacing = vec![255u8; packet.len() / 255];
        lacing.push((packet.len() % 255) as u8);
        out.push(lacing.len() as u8);
        out.extend(lacing);
        out.extend(packet);
        out
    }

    pub fn comments(entries: &[&str]) -> Vec<u8> {
        let mut out = 4u32.to_le_bytes().to_vec();
        out.extend(b"test");
        out.extend((entries.len() as u32).to_le_bytes());
        for entry in entries {
            out.extend((entry.len() as u32).to_le_bytes());
            out.extend(entry.as_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use super::*;

    fn seen(bytes: &[u8], ext: &str) -> AssetInspection {
        look(inspect, bytes, ext).expect("recognised")
    }

    #[track_caller]
    fn check(bytes: &[u8], ext: &str, format: &str, preview: AssetPreview, expected: &[&str]) {
        let found = seen(bytes, ext);
        assert_eq!(found.format, format);
        assert_eq!(found.preview, preview);
        assert_eq!(facts(&found), expected);
        torture(inspect, bytes, ext);
    }

    #[test]
    fn wav_reads_length_tags_and_loop() {
        let mut smpl = vec![0; 28];
        smpl.extend(1u32.to_le_bytes());
        smpl.extend([0; 12]);
        smpl.extend(100u32.to_le_bytes());
        smpl.extend(899u32.to_le_bytes());
        smpl.extend([0; 8]);
        let mut info = b"INFO".to_vec();
        info.extend(chunk(b"INAM", b"Click\0"));
        let wav = riff_file(
            b"WAVE",
            &[
                chunk(b"fmt ", &wave_header(1, 2, 8000, 4, 16)),
                chunk(b"LIST", &info),
                chunk(b"data", &[0; 3200]),
                chunk(b"smpl", &smpl),
            ],
        );
        check(
            &wav,
            "wav",
            "WAV audio",
            AssetPreview::Audio,
            &[
                "Duration: 0.10 s",
                "Codec: PCM",
                "Sample rate: 8 kHz",
                "Channels: Stereo",
                "Bit depth: 16-bit",
                "Title: Click",
                "Loop: Samples 100 to 899",
            ],
        );
    }

    #[test]
    fn wav_extensible_and_adpcm_name_the_real_codec() {
        let mut fmt = wave_header(0xFFFE, 6, 48_000, 24, 32);
        fmt.extend([22, 0, 32, 0, 0x3F, 0, 0, 0, 3, 0]);
        fmt.extend([0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
        let float = riff_file(b"WAVE", &[chunk(b"fmt ", &fmt), chunk(b"data", &[0; 2400])]);
        assert!(facts(&seen(&float, "wav")).contains(&"Codec: Floating-point PCM".into()));

        let adpcm = riff_file(
            b"WAVE",
            &[
                chunk(b"fmt ", &wave_header(2, 1, 22_050, 512, 4)),
                chunk(b"fact", &22_050u32.to_le_bytes()),
                chunk(b"data", &[0; 512]),
            ],
        );
        assert_eq!(
            facts(&seen(&adpcm, "wav"))[..2],
            ["Duration: 1.00 s", "Codec: Microsoft ADPCM"]
        );
    }

    #[test]
    fn rf64_takes_the_long_data_size() {
        let mut wav = b"RF64\xFF\xFF\xFF\xFFWAVE".to_vec();
        let mut ds64 = vec![0; 8];
        ds64.extend(1600u64.to_le_bytes());
        ds64.extend([0; 12]);
        wav.extend(chunk(b"ds64", &ds64));
        wav.extend(chunk(b"fmt ", &wave_header(1, 1, 8000, 2, 16)));
        wav.extend(b"data\xFF\xFF\xFF\xFF");
        wav.extend([0; 1600]);
        wav.extend(chunk(b"cue ", &3u32.to_le_bytes()));
        check(
            &wav,
            "wav",
            "RF64 WAV audio",
            AssetPreview::Audio,
            &[
                "Duration: 0.10 s",
                "Codec: PCM",
                "Sample rate: 8 kHz",
                "Channels: Mono",
                "Bit depth: 16-bit",
                "Cue points: 3",
            ],
        );
    }

    #[test]
    fn wwise_media_is_not_offered_to_the_browser() {
        let mut fmt = wave_header(0xFFFF, 2, 48_000, 0, 0);
        fmt.extend([0x30, 0, 0, 0, 3, 0, 0, 0]);
        fmt.extend(96_000u32.to_le_bytes());
        fmt.resize(0x42, 0);
        let wem = riff_file(b"WAVE", &[chunk(b"fmt ", &fmt), chunk(b"data", &[0; 64])]);
        check(
            &wem,
            "wem",
            "Wwise audio (WEM)",
            AssetPreview::None,
            &[
                "Duration: 2.00 s",
                "Codec: Wwise Vorbis",
                "Sample rate: 48 kHz",
                "Channels: Stereo",
            ],
        );
    }

    fn fsb() -> Vec<u8> {
        let names = b"\x08\0\0\0\x0D\0\0\0jump\0land\0";
        let mut out = b"FSB5".to_vec();
        for n in [1u32, 2, 16, names.len() as u32, 0, 15] {
            out.extend(n.to_le_bytes());
        }
        out.resize(60 + 16, 0);
        out.extend(names);
        out
    }

    #[test]
    fn fmod_banks_list_their_sounds() {
        let expected = ["Sounds: 2", "Codec: Vorbis"];
        check(
            &fsb(),
            "fsb",
            "FMOD sound bank",
            AssetPreview::None,
            &expected,
        );
        let mut snd = vec![0; 12];
        snd.extend(fsb());
        let bank = riff_file(b"FEV ", &[chunk(b"FMT ", &[0; 8]), chunk(b"SND ", &snd)]);
        check(&bank, "bank", "FMOD bank", AssetPreview::None, &expected);
        let listing = seen(&bank, "bank").listing.unwrap();
        assert_eq!((listing.total, listing.truncated), (Some(2), false));
        assert_eq!(listing.entries[1].name, "land");
    }

    #[test]
    fn wwise_bank_lists_embedded_media() {
        let mut head = 140u32.to_le_bytes().to_vec();
        head.extend(77u32.to_le_bytes());
        let mut index = Vec::new();
        for n in [901u32, 0, 64, 902, 64, 32] {
            index.extend(n.to_le_bytes());
        }
        let bank = [
            chunk(b"BKHD", &head),
            chunk(b"DIDX", &index),
            chunk(b"DATA", &[0; 96]),
            chunk(b"HIRC", &5u32.to_le_bytes()),
        ]
        .concat();
        check(
            &bank,
            "bnk",
            "Wwise sound bank",
            AssetPreview::None,
            &[
                "Bank version: 140",
                "Bank ID: 77",
                "Embedded sounds: 2",
                "Sound objects: 5",
            ],
        );
        let listing = seen(&bank, "bnk").listing.unwrap();
        assert_eq!(listing.entries[1].name, "902.wem");
        assert_eq!(listing.entries[1].size_bytes, Some(32));
    }

    #[test]
    fn soundfont_counts_presets() {
        let mut info = b"INFO".to_vec();
        info.extend(chunk(b"INAM", b"Piano\0"));
        let mut presets = b"pdta".to_vec();
        presets.extend(chunk(b"phdr", &[0; 38 * 3]));
        let bank = riff_file(b"sfbk", &[chunk(b"LIST", &info), chunk(b"LIST", &presets)]);
        check(
            &bank,
            "sf2",
            "SoundFont bank",
            AssetPreview::None,
            &["Title: Piano", "Presets: 2"],
        );
    }

    fn mp3_frames(count: usize, first: &[u8]) -> Vec<u8> {
        // MPEG-1 layer III, 128 kbps, 44.1 kHz, stereo, no padding: 417 bytes.
        let mut out = Vec::new();
        for i in 0..count {
            let start = out.len();
            out.extend([0xFF, 0xFB, 0x90, 0x00]);
            if i == 0 {
                out.resize(start + 36, 0);
                out.extend(first);
            }
            out.resize(start + 417, 0);
        }
        out
    }

    fn id3_tag() -> Vec<u8> {
        let mut frames = b"TIT2\0\0\0\x07\0\0\x01\xFF\xFEH\0i\0".to_vec();
        frames.extend(b"TPE1\0\0\0\x04\0\0\0Abc");
        frames.extend([0; 20]);
        let mut out = b"ID3\x03\0\0\0\0\0".to_vec();
        out.push(frames.len() as u8);
        out.extend(frames);
        out
    }

    #[test]
    fn mp3_without_a_count_is_an_estimate() {
        let mut mp3 = id3_tag();
        mp3.extend(mp3_frames(40, b""));
        check(
            &mp3,
            "",
            "MP3 audio",
            AssetPreview::Audio,
            &[
                "Duration: about 1.04 s",
                "Sample rate: 44.1 kHz",
                "Channels: Stereo",
                "Bitrate: 128 kbps",
                "Title: Hi",
                "Artist: Abc",
            ],
        );
    }

    #[test]
    fn mp3_that_opens_with_silence_is_not_constant() {
        // 100 frames of 32 kbps, then 100 of 128.
        let quiet_start = |first: &[u8]| {
            let mut out = Vec::new();
            for i in 0..100 {
                let start = out.len();
                out.extend([0xFF, 0xFB, 0x10, 0x00]);
                if i == 0 {
                    out.resize(start + 36, 0);
                    out.extend(first);
                }
                out.resize(start + 104, 0);
            }
            out.extend(mp3_frames(100, b""));
            out
        };
        assert_eq!(
            facts(&seen(&quiet_start(b""), "mp3")),
            ["Sample rate: 44.1 kHz", "Channels: Stereo"]
        );
        // The length is stated here, so the average can be worked out.
        let counted = facts(&seen(&quiet_start(b"Xing\0\0\0\x01\0\0\0\xC8"), "mp3"));
        assert_eq!(counted[0], "Duration: 5.22 s");
        assert_eq!(counted[3], "Bitrate: 80 kbps average");
    }

    #[test]
    fn mp3_frame_count_is_exact() {
        // A header frame may be smaller than the sound; it is not a change.
        let mut mp3 = vec![0xFF, 0xFB, 0x50, 0];
        mp3.resize(36, 0);
        mp3.extend(b"Info\0\0\0\x01\0\0\0\x08");
        mp3.resize(208, 0);
        mp3.extend(mp3_frames(8, b""));
        assert_eq!(facts(&seen(&mp3, "mp3"))[3], "Bitrate: 128 kbps");
        let xing = b"Info\0\0\0\x01\0\0\x03\xE8";
        assert_eq!(
            facts(&seen(&mp3_frames(8, xing), "mp3"))[0],
            "Duration: 0:26"
        );
        let vbri = b"VBRI\0\x01\0\0\0\0\0\0\0\0\0\0\x03\xE8";
        assert_eq!(
            facts(&seen(&mp3_frames(8, vbri), "mp3"))[0],
            "Duration: 0:26"
        );
    }

    #[test]
    fn mp3_drops_encoder_padding_and_reads_an_old_tag() {
        // 1000 frames less 1105 samples of delay and 1000 of padding.
        let mut xing = b"Info\0\0\0\x0F\0\0\x03\xE8".to_vec();
        xing.resize(120, 0);
        xing.extend(b"LAME3.100");
        xing.resize(141, 0);
        xing.extend([0x45, 0x13, 0xE8, 0]);
        let info = Mp3Frame {
            layer: 3,
            rate: 44_100,
            kbps: 128,
            len: 417,
            samples: 1152,
            mono: false,
            identity: 0,
        };
        let mut mp3 = mp3_frames(8, &xing);
        assert_eq!(
            mp3_counted_samples(&mp3, &info),
            Some(1_152_000 - 1105 - 1000)
        );
        let mut tag = b"TAGOld song".to_vec();
        tag.resize(33, 0);
        tag.extend(b"Old band");
        tag.resize(128, 0);
        mp3.extend(tag);
        assert_eq!(
            facts(&seen(&mp3, "mp3"))[4..],
            ["Title: Old song", "Artist: Old band"]
        );
    }

    #[test]
    fn a_stray_sync_word_is_not_sound() {
        let mut one = mp3_frames(1, b"");
        one.extend([0x11; 4000]);
        assert!(look(inspect, &one, "mp3").is_none());
        // UTF-16 text starts with bytes that look like a layer I frame.
        let text: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("hello there ".repeat(200).bytes().flat_map(|c| [c, 0]))
            .collect();
        assert!(look(inspect, &text, "txt").is_none());
        // Three frames do for a file named .mp3, not for one that is not.
        let mut three = mp3_frames(3, b"");
        three.extend([0; 100]);
        assert!(look(inspect, &three, "bin").is_none());
        assert!(look(inspect, &three, "mp3").is_some());
        assert!(look(inspect, &[0; 5000], "mp3").is_none());
        assert!(look(inspect, &[0xFF; 5000], "mp3").is_none());
        assert!(look(inspect, &[0xFF; 5000], "aac").is_none());
    }

    #[test]
    fn adts_counts_frames() {
        // AAC-LC, 44.1 kHz, stereo, 64 bytes a frame.
        let mut frame = vec![0xFF, 0xF1, 0x50, 0x80, 0x08, 0x1F, 0xFC];
        frame.resize(64, 0);
        check(
            &frame.repeat(43),
            "aac",
            "AAC audio",
            AssetPreview::Audio,
            &[
                "Duration: 1.00 s",
                "Sample rate: 44.1 kHz",
                "Channels: Stereo",
            ],
        );
        let long = frame.repeat(430 * 60);
        assert_eq!(facts(&seen(&long, "aac"))[0], "Duration: about 9:59");
    }

    fn flac_info() -> Vec<u8> {
        let mut info = vec![0; 10];
        let packed: u64 = 44_100 << 44 | 1 << 41 | 23 << 36 | 88_200;
        info.extend(packed.to_be_bytes());
        info.resize(34, 0);
        info
    }

    #[test]
    fn flac_reads_stream_info_and_comments() {
        let mut out = b"fLaC\0\0\0\x22".to_vec();
        out.extend(flac_info());
        let tags = comments(&["title=Song", "ARTIST=Someone", "ALBUM=Record"]);
        out.extend((0x8400_0000 | tags.len() as u32).to_be_bytes());
        out.extend(tags);
        let expected = [
            "Duration: 2.00 s",
            "Sample rate: 44.1 kHz",
            "Channels: Stereo",
            "Bit depth: 24-bit",
            "Title: Song",
            "Artist: Someone",
            "Album: Record",
        ];
        check(&out, "flac", "FLAC audio", AssetPreview::Audio, &expected);
        let mut tagged = b"ID3\x04\0\0\0\0\0\0".to_vec();
        tagged.extend(out);
        check(&tagged, "", "FLAC audio", AssetPreview::Audio, &expected);
    }

    fn vorbis_head() -> Vec<u8> {
        let mut head = b"\x01vorbis\0\0\0\0\x02".to_vec();
        head.extend(48_000u32.to_le_bytes());
        head.resize(30, 0);
        head
    }

    #[test]
    fn ogg_vorbis_and_opus_take_length_from_the_last_page() {
        let mut tags = b"\x03vorbis".to_vec();
        tags.extend(comments(&["TITLE=Tune"]));
        let vorbis = [
            ogg_bytes(true, 7, 0, &vorbis_head()),
            ogg_bytes(false, 7, 0, &tags),
            ogg_bytes(false, 7, 144_000, &[0; 300]),
            ogg_bytes(false, 7, u64::MAX, &[0; 30]),
        ]
        .concat();
        check(
            &vorbis,
            "ogg",
            "Ogg Vorbis audio",
            AssetPreview::Audio,
            &[
                "Duration: 3.00 s",
                "Sample rate: 48 kHz",
                "Channels: Stereo",
                "Title: Tune",
            ],
        );
        let mut tags = b"OpusTags".to_vec();
        tags.extend(comments(&["ARTIST=Voice"]));
        let opus = [
            ogg_bytes(true, 9, 0, b"OpusHead\x01\x01\x38\x01\x80\xBB\0\0\0\0\0"),
            ogg_bytes(false, 9, 0, &tags),
            ogg_bytes(false, 9, 48_312, &[0; 30]),
        ]
        .concat();
        check(
            &opus,
            "opus",
            "Ogg Opus audio",
            AssetPreview::Audio,
            &[
                "Duration: 1.00 s",
                "Sample rate: 48 kHz",
                "Channels: Mono",
                "Artist: Voice",
            ],
        );
    }

    #[test]
    fn ogg_flac_and_speex() {
        let mut head = b"\x7fFLAC\x01\0\0\x01fLaC\0\0\0\x22".to_vec();
        head.extend(flac_info());
        let mut tags = b"\x84\0\0\0".to_vec();
        tags.extend(comments(&["TITLE=Hymn"]));
        let flac = [
            ogg_bytes(true, 1, 0, &head),
            ogg_bytes(false, 1, 0, &tags),
            ogg_bytes(false, 1, 44_100, &[0; 30]),
        ]
        .concat();
        assert_eq!(seen(&flac, "oga").format, "Ogg FLAC audio");
        let found = facts(&seen(&flac, "oga"));
        assert_eq!(found[0], "Duration: 1.00 s");
        assert_eq!(found[4], "Title: Hymn");
        let mut head = b"Speex   ".to_vec();
        head.resize(36, 0);
        head.extend(16_000u32.to_le_bytes());
        head.extend([0; 8]);
        head.extend(1u32.to_le_bytes());
        head.resize(80, 0);
        let speex = [
            ogg_bytes(true, 1, 0, &head),
            ogg_bytes(false, 1, 8_000, &[0; 30]),
        ]
        .concat();
        check(
            &speex,
            "spx",
            "Ogg Speex audio",
            AssetPreview::None,
            &["Duration: 0.50 s", "Sample rate: 16 kHz", "Channels: Mono"],
        );
    }

    #[test]
    fn ogg_theora_is_video() {
        let mut head = b"\x80theora\x03\x02\x01\0\x28\0\x1E".to_vec();
        head.extend([0, 2, 0x80, 0, 1, 0xE0, 0, 0]);
        head.extend(25u32.to_be_bytes());
        head.extend(1u32.to_be_bytes());
        head.resize(40, 0);
        head.extend((6u16 << 5).to_be_bytes());
        let video = [
            ogg_bytes(true, 1, 0, &head),
            ogg_bytes(true, 2, 0, &vorbis_head()),
            ogg_bytes(false, 1, 40 << 6 | 10, &[0; 30]),
        ]
        .concat();
        let found = seen(&video, "ogv");
        assert_eq!(found.kind, AssetKind::Video);
        check(
            &video,
            "ogv",
            "Ogg Theora video",
            AssetPreview::Video,
            &[
                "Duration: 2.00 s",
                "Dimensions: 640 × 480",
                "Frame rate: 25 fps",
                "Video codec: Theora",
                "Audio codec: Vorbis",
                "Sample rate: 48 kHz",
                "Channels: Stereo",
            ],
        );
    }

    fn big_chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
        out
    }

    #[test]
    fn aiff_reads_the_extended_rate() {
        let mut comm = vec![0, 1];
        comm.extend(22_050u32.to_be_bytes());
        comm.extend([0, 16, 0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        comm.extend(b"sowt");
        let mut body = b"AIFC".to_vec();
        body.extend(big_chunk(b"COMM", &comm));
        body.extend(big_chunk(b"NAME", b"Bell"));
        check(
            &big_chunk(b"FORM", &body),
            "aif",
            "AIFF-C audio",
            AssetPreview::Audio,
            &[
                "Duration: 0.50 s",
                "Codec: PCM",
                "Sample rate: 44.1 kHz",
                "Channels: Mono",
                "Bit depth: 16-bit",
                "Title: Bell",
            ],
        );
        assert!(look(inspect, &big_chunk(b"FORM", b"ILBMxxxx"), "iff").is_none());
    }

    #[test]
    fn aiff_c_packets_are_not_samples() {
        let file = |codec: &[u8; 4]| {
            // 500 packets at 32 kHz.
            let mut comm = vec![0, 1, 0, 0, 1, 0xF4];
            comm.extend([0, 16, 0x40, 0x0D, 0xFA, 0, 0, 0, 0, 0, 0, 0]);
            comm.extend(codec);
            let mut body = b"AIFC".to_vec();
            body.extend(big_chunk(b"COMM", &comm));
            facts(&seen(&big_chunk(b"FORM", &body), "aifc"))
        };
        assert_eq!(file(b"ima4")[..2], ["Duration: 1.00 s", "Codec: IMA ADPCM"]);
        // Nothing says how long a packet of this one is.
        assert_eq!(file(b"QDM2")[0], "Codec: QDM2");
    }

    #[test]
    fn au_and_caf() {
        let mut au = b".snd".to_vec();
        for n in [24u32, u32::MAX, 3, 8000, 1] {
            au.extend(n.to_be_bytes());
        }
        au.extend([0; 1600]);
        let expected = [
            "Duration: 0.10 s",
            "Codec: PCM",
            "Sample rate: 8 kHz",
            "Channels: Mono",
            "Bit depth: 16-bit",
        ];
        check(&au, "au", "AU audio", AssetPreview::None, &expected);

        let mut caf = b"caff\0\x01\0\0desc".to_vec();
        caf.extend(32u64.to_be_bytes());
        caf.extend(8000f64.to_be_bytes());
        caf.extend(b"lpcm");
        for n in [0u32, 2, 1, 1, 16] {
            caf.extend(n.to_be_bytes());
        }
        caf.extend(b"data");
        caf.extend(u64::MAX.to_be_bytes());
        caf.extend([0; 1604]);
        check(
            &caf,
            "caf",
            "Core Audio file",
            AssetPreview::None,
            &expected,
        );
    }

    #[test]
    fn amr_counts_frames_only_when_they_fill_the_file() {
        let mut amr = b"#!AMR\n".to_vec();
        for _ in 0..50 {
            amr.push(0x3C);
            amr.extend([0; 31]);
        }
        let expected = ["Duration: 1.00 s", "Sample rate: 8 kHz", "Channels: Mono"];
        check(&amr, "amr", "AMR audio", AssetPreview::None, &expected);
        amr.push(0x3C);
        assert_eq!(facts(&seen(&amr, "amr")), expected[1..]);
    }

    #[test]
    fn midi_header() {
        let midi = b"MThd\0\0\0\x06\0\x01\0\x05\x01\xE0MTrk\0\0\0\0";
        check(
            midi,
            "mid",
            "MIDI sequence",
            AssetPreview::None,
            &[
                "Tracks: 5",
                "MIDI format: 1 (simultaneous tracks)",
                "Tempo division: 480 ticks per beat",
            ],
        );
        let smpte = b"MThd\0\0\0\x06\0\0\0\x01\xE7\x28";
        assert_eq!(
            facts(&seen(smpte, "mid"))[2],
            "Tempo division: 25 frames per second, 40 ticks per frame"
        );
    }

    #[test]
    fn tracker_modules() {
        let mut xm =
            b"Extended Module: Space Song          \x1AFastTracker v2.00   \x04\x01".to_vec();
        xm.extend(276u32.to_le_bytes());
        for n in [12u16, 0, 8, 9, 10, 1, 6, 125] {
            xm.extend(n.to_le_bytes());
        }
        check(
            &xm,
            "xm",
            "FastTracker 2 module",
            AssetPreview::None,
            &[
                "Title: Space Song",
                "Channels: 8",
                "Patterns: 9",
                "Instruments: 10",
                "Tempo: 125 BPM",
                "Made with: FastTracker v2.00",
            ],
        );

        let mut it = b"IMPMTheme".to_vec();
        it.resize(32, 0);
        for n in [4u16, 5, 6, 7] {
            it.extend(n.to_le_bytes());
        }
        it.resize(64, 0);
        it.extend([32; 10]);
        it.extend([160; 54]);
        check(
            &it,
            "it",
            "Impulse Tracker module",
            AssetPreview::None,
            &[
                "Title: Theme",
                "Channels: 10",
                "Patterns: 7",
                "Instruments: 5",
                "Samples: 6",
            ],
        );

        let mut s3m = b"Boss".to_vec();
        s3m.resize(28, 0);
        s3m.extend([0x1A, 16, 0, 0, 4, 0, 5, 0, 6, 0]);
        s3m.resize(44, 0);
        s3m.extend(b"SCRM");
        s3m.resize(64, 0);
        s3m.extend([0, 1, 8, 9]);
        s3m.extend([255; 28]);
        check(
            &s3m,
            "s3m",
            "Scream Tracker 3 module",
            AssetPreview::None,
            &[
                "Title: Boss",
                "Channels: 4",
                "Patterns: 6",
                "Instruments: 5",
            ],
        );
    }

    #[test]
    fn protracker_needs_a_plausible_header() {
        let mut m = b"Old Tune".to_vec();
        m.resize(950, 0);
        m.extend([3, 127, 0, 1, 2]);
        m.resize(1080, 0);
        m.extend(b"M.K.");
        m.resize(1200, 0);
        check(
            &m,
            "mod",
            "ProTracker module",
            AssetPreview::None,
            &[
                "Title: Old Tune",
                "Channels: 4",
                "Patterns: 3",
                "Song length: 3",
            ],
        );
        m[45] = 200;
        assert!(look(inspect, &m, "mod").is_none());
    }
}
