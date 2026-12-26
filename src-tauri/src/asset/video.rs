// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Moving pictures, and the containers that hold either pictures or sound.
//!
//! ISO media, Matroska and ASF are decided here whichever they turn out to be,
//! so an audio-only file answers with [`AssetKind::Audio`]; Ogg is decided in
//! [`super::audio`] for the same reason. Containers are walked by the sizes
//! they state and never searched, so an index after gigabytes of frames costs
//! a few small reads.

use super::audio::{
    aac_channels, aac_rate, chunk_bytes, chunks, four, fourcc_text, part, ratio, utf16, utf8,
    wave_codec, wave_format, ChunkStyle, Media,
};
use super::field::{u16be, u16le, u32be, u32le, u64be, u64le};
use super::{AssetInspection, AssetKind, AssetPreview, Source};

/// Boxes or elements read from one level of a container.
const MAX_CHILDREN: usize = 512;
/// Tracks described; a file has a few.
const MAX_TRACKS: usize = 32;
/// Bytes read from each end of a stream that has no index.
const PROBE_BYTES: usize = 256 * 1024;

pub(super) fn inspect(src: &mut Source, _ext: &str) -> Option<AssetInspection> {
    let head = src.head().to_vec();
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return matroska(src);
    }
    if head.starts_with(&ASF_HEADER) {
        return Some(asf(src));
    }
    if head.starts_with(b"RIFF") && four(&head, 8) == Some(*b"AVI ") {
        return Some(avi(src));
    }
    if head.starts_with(b"FLV\x01") && u32be(&head, 5) == Some(9) {
        return Some(flv(src));
    }
    iso_media(src, &head)
        .or_else(|| bink(&head))
        .or_else(|| smacker(&head))
        .or_else(|| program_stream(src, &head))
        .or_else(|| transport_stream(src, &head))
}

/// The usual name of a video codec's four-character code, or the code itself.
fn video_codec(code: [u8; 4]) -> String {
    let name = match &code.map(|c| c.to_ascii_lowercase()) {
        b"avc1" | b"avc3" | b"h264" | b"x264" | b"davc" => "H.264",
        b"hvc1" | b"hev1" | b"hevc" | b"h265" | b"x265" | b"dvh1" | b"dvhe" => "H.265",
        b"vp80" | b"vp08" => "VP8",
        b"vp90" | b"vp09" => "VP9",
        b"av01" => "AV1",
        b"mp4v" | b"xvid" | b"divx" | b"dx50" | b"fmp4" => "MPEG-4",
        b"mp42" | b"mp43" | b"div3" => "Microsoft MPEG-4",
        b"mjpg" | b"jpeg" | b"mjpa" | b"mjpb" => "Motion JPEG",
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "Apple ProRes",
        b"wmv1" | b"wmv2" | b"wmv3" => "Windows Media Video",
        b"wvc1" => "VC-1",
        b"s263" | b"h263" => "H.263",
        b"cvid" => "Cinepak",
        b"encv" => "Encrypted",
        [0, 0, 0, 0] => "Uncompressed",
        _ => return fourcc_text(code),
    };
    name.into()
}

// --- ISO base media: MP4, MOV, M4V, M4A, 3GP ---------------------------------

/// A box: its type, and where its content starts and ends.
#[derive(Clone, Copy)]
struct Bx {
    kind: [u8; 4],
    body: u64,
    end: u64,
}

/// The box at `at`, held to `limit`. `None` for a size smaller than its header.
fn box_at(src: &mut Source, at: u64, limit: u64) -> Option<Bx> {
    let header = src.read_up_to(at, 16);
    let kind = four(&header, 4)?;
    let (size, header_len) = match u32be(&header, 0)? {
        // Zero: this box runs to the end of the file.
        0 => (limit.checked_sub(at)?, 8),
        1 => (u64be(&header, 8)?, 16),
        n => (u64::from(n), 8),
    };
    if size < header_len {
        return None;
    }
    Some(Bx {
        kind,
        body: at.checked_add(header_len)?,
        end: at.checked_add(size)?.min(limit),
    })
}

fn boxes(src: &mut Source, mut at: u64, end: u64) -> Vec<Bx> {
    let mut found = Vec::new();
    while found.len() < MAX_CHILDREN && at < end {
        let Some(bx) = box_at(src, at, end) else {
            break;
        };
        found.push(bx);
        at = bx.end;
    }
    found
}

/// The first box down `path` from `parent`.
fn descend(src: &mut Source, parent: Bx, path: &[&[u8; 4]]) -> Option<Bx> {
    path.iter().try_fold(parent, |inside, kind| {
        boxes(src, inside.body, inside.end)
            .into_iter()
            .find(|b| b.kind == **kind)
    })
}

fn box_bytes(src: &mut Source, bx: Bx, most: usize) -> Vec<u8> {
    let n = usize::try_from(bx.end.saturating_sub(bx.body)).unwrap_or(most);
    src.read_up_to(bx.body, n.min(most))
}

/// Timescale and duration, laid out alike in `mvhd` and `mdhd`.
fn time_header(b: &[u8]) -> Option<(u32, u64)> {
    let (scale, duration) = if b.first() == Some(&1) {
        (u32be(b, 20)?, u64be(b, 24)?)
    } else {
        let n = u32be(b, 16)?;
        // All ones says the length is not known.
        (u32be(b, 12)?, if n == u32::MAX { 0 } else { n.into() })
    };
    (scale > 0 && duration != u64::MAX).then_some((scale, duration))
}

fn iso_media(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let first = four(head, 4)?;
    let brand = if first == *b"ftyp" {
        // Under 16 bytes there is no brand, and no writer lists 250 of them.
        if !(16..=1024).contains(&u32be(head, 0)?) {
            return None;
        }
        four(head, 8)?
    } else if matches!(
        &first,
        b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot"
    ) {
        // QuickTime from before `ftyp`. Four letters are thin evidence, so it
        // also needs a movie header, below.
        *b"qt  "
    } else {
        return None;
    };
    // Still pictures, raw photos and image sequences.
    if matches!(
        &brand,
        b"heic"
            | b"heix"
            | b"heim"
            | b"heis"
            | b"hevc"
            | b"hevx"
            | b"hevm"
            | b"hevs"
            | b"mif1"
            | b"mif2"
            | b"msf1"
            | b"avif"
            | b"avis"
            | b"crx "
            | b"jp2 "
            | b"jpx "
            | b"jxl "
    ) {
        return None;
    }

    let len = src.len();
    let mut at = 0;
    let mut moov = None;
    // A fragmented recording has the index first, so this ends early there too.
    for _ in 0..MAX_CHILDREN {
        let Some(bx) = box_at(src, at, len) else {
            break;
        };
        if bx.kind == *b"moov" {
            moov = Some(bx);
            break;
        }
        if bx.end >= len {
            break;
        }
        at = bx.end;
    }

    let mut media = Media::default();
    let (mut pictures, mut sound) = (false, false);
    let mut has_header = false;
    let (mut movie_scale, mut fragments) = (0, None);
    let children = moov.map_or_else(Vec::new, |m| boxes(src, m.body, m.end));
    let mut tracks = 0;
    for child in children {
        match &child.kind {
            b"mvhd" => {
                let b = box_bytes(src, child, 32);
                if let Some((scale, duration)) = time_header(&b) {
                    has_header = true;
                    movie_scale = scale;
                    media.seconds = ratio(duration, scale.into()).filter(|s| *s > 0.0);
                }
            }
            b"trak" if tracks < MAX_TRACKS => {
                tracks += 1;
                iso_track(src, child, &mut media, &mut pictures, &mut sound);
            }
            b"udta" => iso_tags(src, child, &mut media),
            b"mvex" => fragments = Some(child),
            _ => {}
        }
    }
    if let Some(mvex) = fragments {
        // More of the movie follows the index, whose own lengths leave it out.
        media.seconds = descend(src, mvex, &[b"mehd"])
            .map(|b| box_bytes(src, b, 12))
            .and_then(|b| match b.first()? {
                1 => u64be(&b, 4),
                _ => u32be(&b, 4).map(u64::from),
            })
            .and_then(|n| ratio(n, movie_scale.into()));
    }
    if first != *b"ftyp" && !has_header {
        return None;
    }

    let audio_brand = matches!(&brand, b"M4A " | b"M4B " | b"M4P ");
    if audio_brand || (sound && !pictures) {
        let (name, mime) = match &brand {
            b"M4B " => ("M4B audiobook", "audio/mp4"),
            b"qt  " => ("QuickTime audio", "video/quicktime"),
            b"M4A " | b"M4P " => ("M4A audio", "audio/mp4"),
            _ => ("MP4 audio", "audio/mp4"),
        };
        // An M4A picture track is cover art or chapter images.
        media.dimensions = None;
        media.frame_rate = None;
        media.video_codec.clear();
        let playable = brand != *b"M4P ";
        return Some(
            media.apply(
                AssetInspection::new(AssetKind::Audio, name, mime).preview(if playable {
                    AssetPreview::Audio
                } else {
                    AssetPreview::None
                }),
            ),
        );
    }
    let (name, mime, preview) = match &brand {
        b"qt  " => ("QuickTime movie", "video/quicktime", AssetPreview::Video),
        b"M4V " | b"M4VH" | b"M4VP" => ("M4V video", "video/x-m4v", AssetPreview::Video),
        [b'3', b'g', b'2', _] => ("3GPP2 video", "video/3gpp2", AssetPreview::None),
        [b'3', b'g', ..] => ("3GPP video", "video/3gpp", AssetPreview::None),
        _ => ("MP4 video", "video/mp4", AssetPreview::Video),
    };
    Some(media.apply(AssetInspection::new(AssetKind::Video, name, mime).preview(preview)))
}

fn iso_track(
    src: &mut Source,
    track: Bx,
    media: &mut Media,
    pictures: &mut bool,
    sound: &mut bool,
) {
    let Some(mdia) = descend(src, track, &[b"mdia"]) else {
        return;
    };
    let Some(handler) = descend(src, mdia, &[b"hdlr"])
        .map(|b| box_bytes(src, b, 12))
        .and_then(|b| four(&b, 8))
    else {
        return;
    };
    // The first track of each kind is the one a player starts with.
    let video = handler == *b"vide" && !*pictures;
    if !video && (handler != *b"soun" || *sound) {
        return;
    }
    let time = descend(src, mdia, &[b"mdhd"])
        .map(|b| box_bytes(src, b, 32))
        .and_then(|b| time_header(&b));
    if media.seconds.is_none() {
        media.seconds = time.and_then(|(scale, n)| ratio(n, scale.into()).filter(|s| *s > 0.0));
    }
    let table = descend(src, mdia, &[b"minf", b"stbl"]);
    // Four bytes of version, four of count, then the first entry.
    let entry = table
        .and_then(|t| descend(src, t, &[b"stsd"]))
        .map(|b| box_bytes(src, b, 1024))
        .map(|b| part(&b, 8, b.len()).to_vec())
        .unwrap_or_default();
    let code = four(&entry, 4);
    if !video {
        *sound = true;
        if let Some(code) = code {
            iso_sound(code, &entry, media);
        }
        return;
    }
    *pictures = true;
    media.video_codec = code.map(video_codec).unwrap_or_default();
    media.dimensions = u16be(&entry, 32)
        .zip(u16be(&entry, 34))
        .map(|(w, h)| (w.into(), h.into()));
    // A phone held upright stores a sideways picture and a quarter turn.
    let turned = descend(src, track, &[b"tkhd"])
        .map(|b| box_bytes(src, b, 80))
        .is_some_and(|b| {
            let m = if b.first() == Some(&1) { 52 } else { 40 };
            u32be(&b, m) == Some(0)
                && u32be(&b, m + 16) == Some(0)
                && u32be(&b, m + 4).is_some_and(|n| n != 0)
        });
    if turned {
        media.dimensions = media.dimensions.map(|(w, h)| (h, w));
    }
    let samples = table
        .and_then(|t| descend(src, t, &[b"stsz"]))
        .map(|b| box_bytes(src, b, 12))
        .and_then(|b| u32be(&b, 8))
        .filter(|n| *n > 1);
    if let (Some(samples), Some((scale, duration))) = (samples, time) {
        media.frame_rate = ratio(u64::from(samples).saturating_mul(scale.into()), duration);
    }
}

fn iso_sound(code: [u8; 4], entry: &[u8], media: &mut Media) {
    // Version 2 of QuickTime's description moves both to wider fields.
    if u16be(entry, 16) == Some(2) {
        media.channels = u32be(entry, 48).filter(|n| *n <= 1024).unwrap_or(0);
        media.sample_rate = u64be(entry, 40)
            .map(f64::from_bits)
            .filter(|rate| (1.0..=10_000_000.0).contains(rate))
            .map_or(0, |rate| rate.round() as u32);
    } else {
        media.channels = u16be(entry, 24).unwrap_or(0).into();
        media.sample_rate = u16be(entry, 32).unwrap_or(0).into();
    }
    media.audio_codec = match &code {
        b"mp4a" => esds(entry, media),
        b"alac" => "Apple Lossless",
        b"Opus" => "Opus",
        b"fLaC" => "FLAC",
        // The entry's own count is fixed at two for these, whatever they hold.
        b"ac-3" | b"ec-3" => {
            media.channels = dolby_channels(entry);
            if code == *b"ac-3" {
                "AC-3"
            } else {
                "E-AC-3"
            }
        }
        b".mp3" | b"ms\0\x55" => "MP3",
        b"lpcm" | b"ipcm" | b"sowt" | b"twos" | b"raw " | b"in24" | b"in32" => "PCM",
        b"fpcm" | b"fl32" | b"fl64" => "Floating-point PCM",
        b"ima4" => "IMA ADPCM",
        b"ulaw" => "µ-law",
        b"alaw" => "A-law",
        b"samr" | b"sawb" => {
            media.channels = 1;
            if code == *b"samr" {
                "AMR"
            } else {
                "AMR-WB"
            }
        }
        b"drms" => "AAC (protected)",
        b"enca" => "Encrypted",
        _ => {
            media.audio_codec = fourcc_text(code);
            return;
        }
    }
    .into();
}

/// Channels from the box that describes an AC-3 or E-AC-3 stream; zero when it
/// is missing or adds a second layer of speakers.
fn dolby_channels(entry: &[u8]) -> u32 {
    let found = entry.windows(4).enumerate().find_map(|(at, kind)| {
        let b = part(entry, at.saturating_add(4), 8);
        match kind {
            // Rate code, stream version and mode, then the two fields wanted.
            b"dac3" => Some(u16be(b, 0)? >> 2 & 15),
            // Bitrate and count, then the same for the main programme. The
            // extra speakers of 7.1 are in dependent streams, counted next.
            b"dec3" => (b.get(4)? >> 1 & 15 == 0).then_some(u16be(b, 2)? & 15),
            _ => None,
        }
    });
    let Some(mode) = found else {
        return 0;
    };
    let front_and_back = match mode >> 1 {
        1 => 1,
        0 | 2 => 2,
        3 | 4 => 3,
        5 | 6 => 4,
        _ => 5,
    };
    front_and_back + u32::from(mode & 1)
}

struct AacConfig {
    core_rate: u32,
    channels: u32,
    /// The rate after spectral band replication (HE-AAC), or the core's when
    /// there is none. `None` when the configuration does not say.
    rate: Option<u32>,
    /// Whether HE-AAC v2 makes stereo out of one channel, when that is said.
    parametric_stereo: Option<bool>,
}

/// Reads AAC's AudioSpecificConfig. The core of HE-AAC runs at half the rate
/// it plays at, and an extension says so before or after the core's own part.
fn aac_config(b: &[u8]) -> Option<AacConfig> {
    fn take(b: &[u8], pos: &mut usize, n: usize) -> Option<u32> {
        let end = pos.checked_add(n)?;
        let v = (*pos..end).try_fold(0u32, |v, i| {
            Some(v << 1 | u32::from(b.get(i / 8)? >> (7 - i % 8) & 1))
        })?;
        *pos = end;
        Some(v)
    }
    fn rate(b: &[u8], pos: &mut usize) -> Option<u32> {
        match take(b, pos, 4)? {
            15 => take(b, pos, 24).filter(|rate| *rate > 0),
            index => aac_rate(index),
        }
    }
    let pos = &mut 0;
    let object = take(b, pos, 5)?;
    if object == 31 {
        // A longer number, for codecs whose fields differ.
        return None;
    }
    let core_rate = rate(b, pos)?;
    let mut out = AacConfig {
        core_rate,
        channels: aac_channels(take(b, pos, 4)?),
        rate: None,
        parametric_stereo: None,
    };
    if matches!(object, 5 | 29) {
        out.rate = rate(b, pos);
        out.parametric_stereo = (object == 29).then_some(true);
        return Some(out);
    }
    // An older player ignores what comes after the core's part, whose length
    // varies, so the extension has a mark: 0x2B7, then object type 5.
    while let Some(mark) = take(b, &mut { *pos }, 16) {
        if mark != 0x2B7 << 5 | 5 {
            *pos += 1;
            continue;
        }
        *pos += 16;
        out.rate = match take(b, pos, 1) {
            Some(1) => rate(b, pos),
            _ => Some(core_rate),
        };
        if take(b, pos, 11) == Some(0x548) {
            out.parametric_stereo = take(b, pos, 1).map(|bit| bit == 1);
        }
        break;
    }
    Some(out)
}

/// Names what `mp4a` holds, which is not always AAC. AAC's own configuration
/// corrects the rate and channels too: the entry's fields cannot hold 96 kHz
/// and are often left at "stereo".
fn esds(entry: &[u8], media: &mut Media) -> &'static str {
    const UNKNOWN: &str = "MPEG-4 audio";
    // It sits after the entry's fields, or inside QuickTime's `wave` box.
    let Some(at) = entry.windows(4).position(|w| w == b"esds") else {
        return UNKNOWN;
    };
    let b = part(entry, at.saturating_add(8), entry.len());
    /// The content of the descriptor `tag` at the start of `b`.
    fn descriptor(b: &[u8], tag: u8) -> Option<&[u8]> {
        if b.first() != Some(&tag) {
            return None;
        }
        // The length takes up to four bytes, seven bits each.
        let more = b.iter().skip(1).take(3).take_while(|c| **c & 0x80 != 0);
        let start = more.count().checked_add(2)?;
        let len = b
            .get(1..start)?
            .iter()
            .fold(0, |n, c| n << 7 | usize::from(c & 0x7F));
        Some(part(b, start, len))
    }
    let Some(stream) = descriptor(b, 3) else {
        return UNKNOWN;
    };
    let flags = stream.get(2).copied().unwrap_or(0);
    // Dependency and clock references are two optional bytes each; a URL is
    // never used in a file.
    let skip = 3 + if flags & 0x80 != 0 { 2 } else { 0 } + if flags & 0x20 != 0 { 2 } else { 0 };
    let Some(config) = descriptor(part(stream, skip, stream.len()), 4) else {
        return UNKNOWN;
    };
    match config.first() {
        Some(0x40 | 0x66 | 0x67 | 0x68) => {
            let found = descriptor(part(config, 13, config.len()), 5).and_then(aac_config);
            if let Some(aac) = found {
                let doubled = aac.core_rate.saturating_mul(2);
                // Some writers leave HE-AAC to be found by the decoder, and
                // the entry with the rate it plays at is the only sign of it.
                let rate = aac.rate.unwrap_or(if media.sample_rate == doubled {
                    doubled
                } else {
                    aac.core_rate
                });
                media.sample_rate = rate;
                media.channels = match (aac.channels, aac.parametric_stereo) {
                    // Described inside the sound, and the entry's usual two
                    // is what writers put when they do not know.
                    (0, _) if media.channels == 2 => 0,
                    (0, _) => media.channels,
                    (1, Some(true)) => 2,
                    // One channel that may yet be made into two.
                    (1, None) if rate == doubled && media.channels == 2 => 0,
                    (n, _) => n,
                };
            }
            "AAC"
        }
        Some(0x69 | 0x6B) => "MP3",
        Some(0xA5) => "AC-3",
        Some(0xA6) => "E-AC-3",
        Some(0xA9) => "DTS",
        Some(0xDD) => "Vorbis",
        _ => UNKNOWN,
    }
}

/// Title, artist and album: iTunes keeps them in a list, QuickTime as boxes of
/// their own.
fn iso_tags(src: &mut Source, udta: Bx, media: &mut Media) {
    let children = boxes(src, udta.body, udta.end);
    for item in &children {
        let slot = match &item.kind {
            b"\xA9nam" => &mut media.tags.title,
            b"\xA9ART" => &mut media.tags.artist,
            b"\xA9alb" => &mut media.tags.album,
            _ => continue,
        };
        let b = box_bytes(src, *item, 1024);
        // The language is a packed ISO code from 0x400 up; below that it is a
        // number from the old Macintosh, whose text is not UTF-8.
        if u16be(&b, 2).is_some_and(|language| language >= 0x400) {
            *slot = utf8(part(&b, 4, u16be(&b, 0).unwrap_or(0).into()));
        }
    }
    let Some(mut meta) = children.into_iter().find(|b| b.kind == *b"meta") else {
        return;
    };
    meta.body = meta.body.saturating_add(4);
    let Some(list) = descend(src, meta, &[b"ilst"]) else {
        return;
    };
    for item in boxes(src, list.body, list.end) {
        let slot = match &item.kind {
            b"\xA9nam" => &mut media.tags.title,
            b"\xA9ART" => &mut media.tags.artist,
            b"\xA9alb" => &mut media.tags.album,
            _ => continue,
        };
        let data = descend(src, item, &[b"data"]).map(|b| box_bytes(src, b, 1024));
        // Type 1 is UTF-8; four bytes of locale follow it.
        if let Some(b) = data.filter(|b| u32be(b, 0) == Some(1)) {
            *slot = utf8(part(&b, 8, b.len()));
        }
    }
}

// --- Matroska and WebM -------------------------------------------------------

struct Element {
    id: u32,
    body: u64,
    /// `None` when the writer was streaming and did not know.
    size: Option<u64>,
}

impl Element {
    fn end(&self, limit: u64) -> u64 {
        self.size
            .map_or(limit, |n| self.body.saturating_add(n).min(limit))
    }
}

/// The element at `at`. Both numbers in its header start with as many zero bits
/// as they have further bytes.
fn element_at(src: &mut Source, at: u64) -> Option<Element> {
    let b = src.read_up_to(at, 12);
    let id_len = b.first()?.leading_zeros() as usize + 1;
    if id_len > 4 {
        return None;
    }
    let id = b
        .get(..id_len)?
        .iter()
        .fold(0u32, |n, c| n << 8 | u32::from(*c));
    let lead = *b.get(id_len)?;
    let size_len = lead.leading_zeros() as usize + 1;
    if size_len > 8 {
        return None;
    }
    let raw = b
        .get(id_len..id_len + size_len)?
        .iter()
        .fold(0u64, |n, c| n << 8 | u64::from(*c));
    let mask = (1u64 << (7 * size_len)) - 1;
    let size = raw & mask;
    Some(Element {
        id,
        body: at.checked_add((id_len + size_len) as u64)?,
        size: (size != mask).then_some(size),
    })
}

fn elements(src: &mut Source, mut at: u64, end: u64) -> Vec<Element> {
    let mut found = Vec::new();
    while found.len() < MAX_CHILDREN && at < end {
        let Some(element) = element_at(src, at) else {
            break;
        };
        at = element.end(end);
        found.push(element);
    }
    found
}

fn element_bytes(src: &mut Source, element: &Element, most: usize) -> Vec<u8> {
    let n = element.size.and_then(|n| usize::try_from(n).ok());
    src.read_up_to(element.body, n.unwrap_or(0).min(most))
}

fn element_uint(src: &mut Source, element: &Element) -> Option<u64> {
    let b = element_bytes(src, element, 9);
    (1..=8)
        .contains(&b.len())
        .then(|| b.iter().fold(0, |n, c| n << 8 | u64::from(*c)))
}

fn element_float(src: &mut Source, element: &Element) -> Option<f64> {
    let b = element_bytes(src, element, 9);
    match b.len() {
        4 => u32be(&b, 0).map(|n| f64::from(f32::from_bits(n))),
        8 => u64be(&b, 0).map(f64::from_bits),
        _ => None,
    }
}

fn element_rate(src: &mut Source, element: &Element) -> Option<u32> {
    element_float(src, element)
        .filter(|rate| (1.0..=10_000_000.0).contains(rate))
        .map(|rate| rate.round() as u32)
}

fn matroska_codec(id: &str) -> String {
    let name = match id {
        "V_VP8" => "VP8",
        "V_VP9" => "VP9",
        "V_AV1" => "AV1",
        "V_THEORA" => "Theora",
        "V_MPEG1" => "MPEG-1",
        "V_MPEG2" => "MPEG-2",
        "V_MPEG4/ISO/AVC" => "H.264",
        "V_MPEGH/ISO/HEVC" => "H.265",
        "V_MJPEG" => "Motion JPEG",
        "V_PRORES" => "Apple ProRes",
        "V_MS/VFW/FOURCC" => "Windows codec",
        "A_OPUS" => "Opus",
        "A_VORBIS" => "Vorbis",
        "A_FLAC" => "FLAC",
        "A_ALAC" => "Apple Lossless",
        "A_AC3" => "AC-3",
        "A_EAC3" => "E-AC-3",
        "A_TRUEHD" => "TrueHD",
        "A_MPEG/L3" => "MP3",
        "A_MPEG/L2" => "MP2",
        "A_PCM/FLOAT/IEEE" => "Floating-point PCM",
        _ if id.starts_with("V_MPEG4/") => "MPEG-4",
        _ if id.starts_with("A_AAC") => "AAC",
        _ if id.starts_with("A_DTS") => "DTS",
        _ if id.starts_with("A_PCM/") => "PCM",
        _ => return id.to_string(),
    };
    name.into()
}

fn matroska(src: &mut Source) -> Option<AssetInspection> {
    const SEGMENT: u32 = 0x1853_8067;
    const INFO: u32 = 0x1549_A966;
    const TRACKS: u32 = 0x1654_AE6B;
    let len = src.len();
    let mut web = false;
    let mut at = len;
    if let Some(header) = element_at(src, 0) {
        at = header.end(len);
        for child in elements(src, header.body, at) {
            if child.id == 0x4282 {
                match utf8(&element_bytes(src, &child, 32)).as_str() {
                    "webm" => web = true,
                    "matroska" => {}
                    // EBML is a general syntax; this is some other format.
                    _ => return None,
                }
            }
        }
    }
    let mut media = Media::default();
    let mut kinds = Vec::new();
    if let Some(segment) = element_at(src, at).filter(|e| e.id == SEGMENT) {
        let end = segment.end(len);
        let mut at = segment.body;
        let (mut info, mut tracks) = (false, false);
        for _ in 0..MAX_CHILDREN {
            if at >= end || (info && tracks) {
                break;
            }
            let Some(child) = element_at(src, at) else {
                break;
            };
            match child.id {
                INFO => {
                    info = true;
                    matroska_info(src, &child, end, &mut media);
                }
                TRACKS => {
                    tracks = true;
                    for track in elements(src, child.body, child.end(end))
                        .iter()
                        .filter(|e| e.id == 0xAE)
                        .take(MAX_TRACKS)
                    {
                        let inside = track.end(end);
                        kinds.push(matroska_track(src, track, inside, &kinds, &mut media));
                    }
                }
                _ => {}
            }
            at = child.end(end);
        }
    }
    let count = |kind| kinds.iter().filter(|k| **k == kind).count();
    let (sound, subtitles) = (count(2), count(17));
    let out = match (web, sound > 0 && count(1) == 0) {
        (true, false) => AssetInspection::new(AssetKind::Video, "WebM video", "video/webm")
            .preview(AssetPreview::Video),
        (true, true) => AssetInspection::new(AssetKind::Audio, "WebM audio", "audio/webm")
            .preview(AssetPreview::Audio),
        (false, false) => {
            AssetInspection::new(AssetKind::Video, "Matroska video", "video/x-matroska")
        }
        (false, true) => {
            AssetInspection::new(AssetKind::Audio, "Matroska audio", "audio/x-matroska")
        }
    };
    let mut out = media.apply(out);
    if sound > 1 {
        out.fact("Audio tracks", sound.to_string());
    }
    if subtitles > 0 {
        out.fact("Subtitle tracks", subtitles.to_string());
    }
    Some(out)
}

fn matroska_info(src: &mut Source, info: &Element, limit: u64, media: &mut Media) {
    // Nanoseconds a tick; a file may leave out the default.
    let mut scale = 1_000_000;
    let mut ticks = None;
    for child in elements(src, info.body, info.end(limit)) {
        match child.id {
            0x2A_D7B1 => scale = element_uint(src, &child).unwrap_or(scale),
            0x4489 => ticks = element_float(src, &child),
            0x7BA9 => media.tags.title = utf8(&element_bytes(src, &child, 1024)),
            _ => {}
        }
    }
    media.seconds = ticks.map(|t| t * scale as f64 / 1.0e9);
}

/// Reads one track and answers its type; `seen` are the types before it, and
/// only the first track of a type is described.
fn matroska_track(
    src: &mut Source,
    track: &Element,
    limit: u64,
    seen: &[u64],
    media: &mut Media,
) -> u64 {
    let children = elements(src, track.body, limit);
    let kind = children
        .iter()
        .find(|c| c.id == 0x83)
        .and_then(|c| element_uint(src, c))
        .unwrap_or(0);
    if seen.contains(&kind) || !matches!(kind, 1 | 2) {
        return kind;
    }
    for child in &children {
        match (child.id, kind) {
            (0x86, _) => {
                let codec = matroska_codec(&utf8(&element_bytes(src, child, 64)));
                if kind == 1 {
                    media.video_codec = codec;
                } else {
                    media.audio_codec = codec;
                }
            }
            (0x23_E383, 1) => {
                media.frame_rate =
                    element_uint(src, child).and_then(|nanos| ratio(1_000_000_000, nanos));
            }
            (0xE0, 1) => {
                let (mut w, mut h) = (0, 0);
                for field in elements(src, child.body, child.end(limit)) {
                    let side = match field.id {
                        0xB0 => &mut w,
                        0xBA => &mut h,
                        _ => continue,
                    };
                    *side = element_uint(src, &field)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0);
                }
                media.dimensions = Some((w, h));
            }
            (0xE1, 2) => {
                // The specification's defaults for a track that states neither.
                (media.sample_rate, media.channels) = (8000, 1);
                // The rate HE-AAC plays at, twice the one its core has.
                let mut output = None;
                for field in elements(src, child.body, child.end(limit)) {
                    match field.id {
                        0xB5 => {
                            media.sample_rate = element_rate(src, &field).unwrap_or(0);
                        }
                        0x78B5 => output = element_rate(src, &field),
                        0x9F => {
                            media.channels = element_uint(src, &field)
                                .and_then(|n| u32::try_from(n).ok())
                                .filter(|n| *n <= 1024)
                                .unwrap_or(0);
                        }
                        _ => {}
                    }
                }
                media.sample_rate = output.unwrap_or(media.sample_rate);
            }
            _ => {}
        }
    }
    kind
}

// --- ASF: WMV and WMA --------------------------------------------------------

const ASF_HEADER: [u8; 16] = *b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C";
const ASF_FILE: [u8; 16] = *b"\xA1\xDC\xAB\x8C\x47\xA9\xCF\x11\x8E\xE4\x00\xC0\x0C\x20\x53\x65";
const ASF_STREAM: [u8; 16] = *b"\x91\x07\xDC\xB7\xB7\xA9\xCF\x11\x8E\xE6\x00\xC0\x0C\x20\x53\x65";
const ASF_CONTENT: [u8; 16] = *b"\x33\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C";
const ASF_AUDIO: [u8; 16] = *b"\x40\x9E\x69\xF8\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";
const ASF_VIDEO: [u8; 16] = *b"\xC0\xEF\x19\xBC\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";

fn asf(src: &mut Source) -> AssetInspection {
    let mut media = Media::default();
    let (mut pictures, mut sound) = (false, false);
    let end = src
        .read_at(16, 8)
        .and_then(|b| u64le(&b, 0))
        .unwrap_or(0)
        .min(src.len());
    let mut at = 30u64;
    for _ in 0..MAX_CHILDREN {
        if at >= end {
            break;
        }
        let Some(size) = src.read_at(at, 24).and_then(|b| u64le(&b, 16)) else {
            break;
        };
        if size < 24 {
            break;
        }
        let b = src.read_up_to(at, usize::try_from(size).unwrap_or(4096).min(4096));
        let id = part(&b, 0, 16);
        if id == ASF_FILE {
            // Hundreds of nanoseconds, including a preroll in milliseconds. A
            // live broadcast leaves the field meaningless.
            if let (Some(ticks), Some(preroll), Some(flags)) =
                (u64le(&b, 64), u64le(&b, 80), u32le(&b, 88))
            {
                media.seconds = (flags & 1 == 0)
                    .then(|| ticks.checked_sub(preroll.saturating_mul(10_000)))
                    .flatten()
                    .map(|ticks| ticks as f64 / 1.0e7);
            }
        } else if id == ASF_STREAM && part(&b, 24, 16) == ASF_AUDIO {
            if let Some(f) = wave_format(part(&b, 78, 18), false).filter(|_| !sound) {
                media.audio_codec = wave_codec(f.tag);
                media.sample_rate = f.rate;
                media.channels = f.channels;
            }
            sound = true;
        } else if id == ASF_STREAM && part(&b, 24, 16) == ASF_VIDEO {
            if !pictures {
                media.dimensions = u32le(&b, 78).zip(u32le(&b, 82));
                media.video_codec = four(&b, 105).map(video_codec).unwrap_or_default();
            }
            pictures = true;
        } else if id == ASF_CONTENT {
            let length = |at| usize::from(u16le(&b, at).unwrap_or(0));
            let title = length(24);
            media.tags.title = utf16(part(&b, 34, title), false);
            media.tags.artist = utf16(part(&b, 34 + title, length(26)), false);
        }
        at = at.saturating_add(size);
    }
    // Neither media type is registered for decoding by any WebView.
    media.apply(if sound && !pictures {
        AssetInspection::new(AssetKind::Audio, "Windows Media audio", "audio/x-ms-wma")
    } else {
        AssetInspection::new(AssetKind::Video, "Windows Media video", "video/x-ms-wmv")
    })
}

// --- AVI, FLV, Bink, Smacker ---------------------------------------------------

fn avi(src: &mut Source) -> AssetInspection {
    let style = ChunkStyle {
        padded: true,
        ..ChunkStyle::default()
    };
    let mut media = Media::default();
    let (mut pictures, mut sound) = (false, false);
    let len = src.len();
    let list = |src: &mut Source, at: u64, end: u64, kind: &[u8; 4]| {
        let mut found = chunks(src, at, end, style);
        found.retain(|c| {
            c.id == *b"LIST" && src.read_at(c.body, 4).as_deref() == Some(kind.as_slice())
        });
        found
    };
    // The header list comes first, so the frames after it are not walked.
    let header = list(src, 12, len.min(4096), b"hdrl");
    if let Some(header) = header.first() {
        let size = src
            .read_at(header.body.saturating_sub(4), 4)
            .and_then(|b| u32le(&b, 0))
            .unwrap_or(0);
        let end = header.body.saturating_add(size.into());
        let inside = header.body.saturating_add(4);
        for stream in list(src, inside, end, b"strl").iter().take(MAX_TRACKS) {
            let stream_end = stream.body.saturating_add(stream.size);
            let mut kind = [0; 4];
            for c in chunks(src, stream.body.saturating_add(4), stream_end, style) {
                let b = chunk_bytes(src, &c, 64);
                if c.id == *b"strh" {
                    kind = four(&b, 0).unwrap_or_default();
                    if let (b"vids", false, Some(scale), Some(rate), Some(frames)) =
                        (&kind, pictures, u32le(&b, 20), u32le(&b, 24), u32le(&b, 32))
                    {
                        media.frame_rate = ratio(rate.into(), scale.into());
                        media.seconds =
                            ratio(u64::from(frames).saturating_mul(scale.into()), rate.into());
                    }
                } else if c.id == *b"strf" && kind == *b"vids" && !pictures {
                    pictures = true;
                    // A negative height is a picture stored top row first.
                    media.dimensions = u32le(&b, 4)
                        .zip(u32le(&b, 8))
                        .map(|(w, h)| (w, i32::from_ne_bytes(h.to_ne_bytes()).unsigned_abs()));
                    media.video_codec = four(&b, 16).map(video_codec).unwrap_or_default();
                } else if c.id == *b"strf" && kind == *b"auds" && !sound {
                    sound = true;
                    if let Some(f) = wave_format(&b, false) {
                        media.audio_codec = wave_codec(f.tag);
                        media.sample_rate = f.rate;
                        media.channels = f.channels;
                    }
                }
            }
        }
    }
    media.apply(AssetInspection::new(
        AssetKind::Video,
        "AVI video",
        "video/x-msvideo",
    ))
}

fn flv(src: &mut Source) -> AssetInspection {
    let mut media = Media::default();
    // The first tag is normally a script tag of named numbers.
    let b = src.read_up_to(13, 16 * 1024);
    if b.first() == Some(&18) {
        let size = u32be(&b, 0).map_or(0, |n| n & 0xFF_FFFF);
        let b = part(&b, 11, usize::try_from(size).unwrap_or(0));
        // Each is a length, a name, a zero for "number" and the number.
        let number = |name: &str| {
            let mut key = vec![0, u8::try_from(name.len()).ok()?];
            key.extend(name.bytes());
            key.push(0);
            let at = b.windows(key.len()).position(|w| w == key)?;
            u64be(b, at.checked_add(key.len())?)
                .map(f64::from_bits)
                .filter(|n| n.is_finite() && *n > 0.0)
        };
        let whole = |name| {
            number(name)
                .filter(|n| *n < 1.0e7)
                .map(|n| n.round() as u32)
        };
        media.seconds = number("duration");
        media.dimensions = whole("width").zip(whole("height"));
        media.frame_rate = number("framerate");
        media.video_codec = match whole("videocodecid") {
            Some(2) => "Sorenson H.263",
            Some(3 | 6) => "Screen video",
            Some(4 | 5) => "VP6",
            Some(7) => "H.264",
            _ => "",
        }
        .into();
        media.audio_codec = match whole("audiocodecid") {
            Some(1) => "ADPCM",
            Some(2 | 14) => "MP3",
            Some(3) => "PCM",
            Some(4..=6) => "Nellymoser",
            Some(10) => "AAC",
            Some(11) => "Speex",
            _ => "",
        }
        .into();
        media.sample_rate = whole("audiosamplerate").unwrap_or(0);
    }
    media.apply(AssetInspection::new(
        AssetKind::Video,
        "FLV video",
        "video/x-flv",
    ))
}

fn bink(b: &[u8]) -> Option<AssetInspection> {
    let revision = *b.get(3)?;
    let name = match b.get(..3)? {
        b"BIK" => "Bink video",
        b"KB2" => "Bink 2 video",
        _ => return None,
    };
    let (frames, w, h) = (u32le(b, 8)?, u32le(b, 20)?, u32le(b, 24)?);
    let (rate, per, tracks) = (u32le(b, 28)?, u32le(b, 32)?, u32le(b, 40)?);
    let side = 1..=32_767;
    if !revision.is_ascii_lowercase()
        || !side.contains(&w)
        || !side.contains(&h)
        || frames == 0
        || tracks > 256
    {
        return None;
    }
    let mut media = Media {
        seconds: ratio(u64::from(frames).saturating_mul(per.into()), rate.into()),
        dimensions: Some((w, h)),
        frame_rate: ratio(rate.into(), per.into()),
        ..Media::default()
    };
    // Later revisions put one more field before the per-track tables.
    let extra = matches!((name, revision), ("Bink video", b'k'))
        || (name == "Bink 2 video" && matches!(revision, b'i'..=b'k'));
    if tracks > 0 {
        let at = usize::try_from(tracks).ok()?.saturating_mul(4) + if extra { 48 } else { 44 };
        if let (Some(rate), Some(flags)) = (u16le(b, at), u16le(b, at + 2)) {
            media.sample_rate = rate.into();
            media.channels = if flags & 0x2000 != 0 { 2 } else { 1 };
        }
    }
    let mut out = media.apply(AssetInspection::new(
        AssetKind::Video,
        name,
        "video/vnd.radgamettools.bink",
    ));
    out.fact("Audio tracks", tracks.to_string());
    Some(out)
}

fn smacker(b: &[u8]) -> Option<AssetInspection> {
    if !matches!(b.get(..4)?, b"SMK2" | b"SMK4") {
        return None;
    }
    let (w, h, frames) = (u32le(b, 4)?, u32le(b, 8)?, u32le(b, 12)?);
    let side = 1..=32_767;
    if !side.contains(&w) || !side.contains(&h) || frames == 0 {
        return None;
    }
    // Positive counts milliseconds a frame, negative hundredths of one.
    let pace = i32::from_ne_bytes(u32le(b, 16)?.to_ne_bytes());
    let frame = f64::from(pace.unsigned_abs()) / if pace < 0 { 1.0e5 } else { 1.0e3 };
    let media = Media {
        seconds: Some(f64::from(frames) * frame),
        dimensions: Some((w, h)),
        frame_rate: (frame > 0.0).then(|| 1.0 / frame),
        ..Media::default()
    };
    Some(media.apply(AssetInspection::new(
        AssetKind::Video,
        "Smacker video",
        "video/vnd.radgamettools.smacker",
    )))
}

// --- MPEG program and transport streams ----------------------------------------

/// Ticks of the 90 kHz clock before its 33-bit counter wraps.
const CLOCK_WRAP: u64 = 1 << 33;

/// Seconds between the first and last clock value. The last frame's own length
/// is not in it, so callers mark it as an estimate.
fn clock_span(first: u64, last: u64) -> f64 {
    let ticks = last.wrapping_sub(first) & (CLOCK_WRAP - 1);
    ticks as f64 / 90_000.0
}

/// The clock in a pack header, whose fixed marker bits are also what tells it
/// from four bytes that happen to match. True for MPEG-2.
fn pack_clock(b: &[u8]) -> Option<(u64, bool)> {
    if !b.starts_with(&[0, 0, 1, 0xBA]) {
        return None;
    }
    let c: [u64; 5] = [
        (*b.get(4)?).into(),
        (*b.get(5)?).into(),
        (*b.get(6)?).into(),
        (*b.get(7)?).into(),
        (*b.get(8)?).into(),
    ];
    if c[0] & 0xC4 == 0x44 && c[2] & 4 != 0 && c[4] & 4 != 0 {
        let high = (c[0] >> 3 & 7) << 30 | (c[0] & 3) << 28 | c[1] << 20;
        let low = (c[2] >> 3) << 15 | (c[2] & 3) << 13 | c[3] << 5 | c[4] >> 3;
        Some((high | low, true))
    } else if c[0] & 0xF1 == 0x21 && c[2] & 1 != 0 && c[4] & 1 != 0 {
        let high = (c[0] >> 1 & 7) << 30 | c[1] << 22;
        Some((high | (c[2] >> 1) << 15 | c[3] << 7 | c[4] >> 1, false))
    } else {
        None
    }
}

/// Size, frame rate and codec from an MPEG-1 or -2 sequence header.
fn sequence_header(b: &[u8], media: &mut Media) -> Option<()> {
    if !b.starts_with(&[0, 0, 1, 0xB3]) {
        return None;
    }
    let size = u32be(b, 4)?;
    let (w, h) = (size >> 20, size >> 8 & 0xFFF);
    let rate = match size & 15 {
        1 => 24_000.0 / 1001.0,
        2 => 24.0,
        3 => 25.0,
        4 => 30_000.0 / 1001.0,
        5 => 30.0,
        6 => 50.0,
        7 => 60_000.0 / 1001.0,
        8 => 60.0,
        _ => return None,
    };
    // The last is a marker bit inside the bitrate and buffer fields.
    if w == 0 || h == 0 || size >> 4 & 15 == 0 || b.get(10)? & 0x20 == 0 {
        return None;
    }
    media.dimensions = Some((w, h));
    media.frame_rate = Some(rate);
    // MPEG-2 always extends the header, right after it and its tables.
    let extended = part(b, 12, 160)
        .windows(5)
        .any(|w| w.starts_with(&[0, 0, 1, 0xB5]) && w.last().is_some_and(|c| c >> 4 == 1));
    media.video_codec = if extended { "MPEG-2" } else { "MPEG-1" }.into();
    Some(())
}

/// Whether a program stream has a packet of MPEG audio. Packets are followed
/// by the lengths they state: the same four bytes turn up inside other sound
/// and pictures too.
fn has_mpeg_audio(b: &[u8]) -> bool {
    let mut at = 0usize;
    while let Some([zero, nought, one, id]) = four(b, at) {
        let size = match ([zero, nought, one], id) {
            ([0, 0, 1], 0xC0..=0xDF) => return true,
            ([0, 0, 1], 0xBA) => match pack_clock(part(b, at, 9)) {
                Some((_, true)) => b.get(at + 13).map(|c| 14 + usize::from(c & 7)),
                Some(_) => Some(12),
                None => None,
            },
            ([0, 0, 1], 0xBB..=0xFF) => u16be(b, at + 4)
                .filter(|n| *n > 0)
                .map(|n| 6 + usize::from(n)),
            _ => None,
        };
        at = match size {
            Some(size) => at + size,
            // Lost, or padding: the next pack header is a place to go on from.
            None => {
                let next = (at + 1..b.len()).find(|at| pack_clock(part(b, *at, 9)).is_some());
                let Some(next) = next else {
                    return false;
                };
                next
            }
        };
    }
    false
}

fn program_stream(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let mut media = Media::default();
    if sequence_header(head, &mut media).is_some() {
        return Some(media.apply(AssetInspection::new(
            AssetKind::Video,
            "MPEG video stream",
            "video/mpeg",
        )));
    }
    let (first, second_version) = pack_clock(head)?;
    let start = src.read_up_to(0, PROBE_BYTES);
    for (at, w) in start.windows(4).enumerate() {
        if !w.starts_with(&[0, 0, 1]) {
            continue;
        }
        if w.last() == Some(&0xB3) && media.dimensions.is_none() {
            sequence_header(part(&start, at, 256), &mut media);
        }
    }
    if has_mpeg_audio(&start) {
        media.audio_codec = "MPEG audio".into();
    }
    let tail = src.read_up_to(src.len().saturating_sub(PROBE_BYTES as u64), PROBE_BYTES);
    let last = (0..tail.len())
        .rev()
        .find_map(|at| pack_clock(part(&tail, at, 9)))
        .filter(|(_, version)| *version == second_version);
    media.seconds = last.map(|(last, _)| clock_span(first, last));
    media.estimated = true;
    Some(media.apply(AssetInspection::new(
        AssetKind::Video,
        "MPEG program stream",
        "video/mpeg",
    )))
}

/// One 188-byte packet's parts.
struct Packet<'a> {
    pid: u16,
    starts: bool,
    clock: Option<u64>,
    payload: &'a [u8],
}

fn packet(b: &[u8]) -> Option<Packet<'_>> {
    if b.first() != Some(&0x47) {
        return None;
    }
    let word = u16be(b, 1)?;
    let control = b.get(3)? >> 4 & 3;
    let mut payload_at = 4;
    let mut clock = None;
    if control & 2 != 0 {
        let n = usize::from(*b.get(4)?);
        payload_at = 5 + n;
        if n >= 7 && b.get(5)? & 0x10 != 0 {
            clock = Some(u64::from(u32be(b, 6)?) << 1 | u64::from(b.get(10)? >> 7));
        }
    }
    Some(Packet {
        pid: word & 0x1FFF,
        starts: word & 0x4000 != 0,
        clock,
        payload: if control & 1 != 0 {
            part(b, payload_at, 188)
        } else {
            &[]
        },
    })
}

/// The table in a packet that starts one, without its checksum.
fn section(payload: &[u8], table: u8) -> Option<&[u8]> {
    let at = usize::from(*payload.first()?).checked_add(1)?;
    let b = payload.get(at..)?;
    if b.first() != Some(&table) {
        return None;
    }
    let len = usize::from(u16be(b, 1)? & 0xFFF);
    Some(part(b, 0, len.checked_sub(1)?))
}

fn transport_stream(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    // A camera's variant puts a four-byte time stamp before every packet.
    let (step, lead) = [(188usize, 0usize), (192, 4)]
        .into_iter()
        .find(|(step, lead)| {
            // One letter a packet is all the signature there is, so every
            // packet in reach has to have it.
            let mut marks = head.iter().skip(*lead).step_by(*step);
            head.len() >= step * 5 && marks.all(|c| *c == 0x47)
        })?;
    let mut media = Media::default();
    let (mut pictures, mut sound) = (false, false);
    let (mut map_pid, mut mapped) = (None, false);
    let mut first = None;
    let start = src.read_up_to(0, PROBE_BYTES);
    for raw in start.chunks_exact(step) {
        let Some(p) = packet(part(raw, lead, 188)) else {
            break;
        };
        if first.is_none() {
            first = p.clock.map(|clock| (p.pid, clock));
        }
        if p.starts && p.pid == 0 && map_pid.is_none() {
            // Four bytes a programme; number zero is the network's own table.
            map_pid = section(p.payload, 0).and_then(|table| {
                part(table, 8, table.len())
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .find(|e| u16be(*e, 0) != Some(0))
                    .and_then(|e| u16be(e, 2))
                    .map(|pid| pid & 0x1FFF)
            });
        } else if p.starts && Some(p.pid) == map_pid && !mapped {
            let Some(table) = section(p.payload, 2) else {
                continue;
            };
            mapped = true;
            let mut at = 12 + usize::from(u16be(table, 10).unwrap_or(0) & 0xFFF);
            while let (Some(kind), Some(info)) = (table.get(at), u16be(table, at + 3)) {
                let (video, name) = match kind {
                    0x01 => (true, "MPEG-1"),
                    0x02 => (true, "MPEG-2"),
                    0x10 => (true, "MPEG-4"),
                    0x1B => (true, "H.264"),
                    0x24 => (true, "H.265"),
                    0x03 | 0x04 => (false, "MPEG audio"),
                    0x0F | 0x11 => (false, "AAC"),
                    0x81 => (false, "AC-3"),
                    0x87 => (false, "E-AC-3"),
                    _ => (false, ""),
                };
                if video && !pictures {
                    pictures = true;
                    media.video_codec = name.into();
                } else if !video && !name.is_empty() && !sound {
                    sound = true;
                    media.audio_codec = name.into();
                }
                at += 5 + usize::from(info & 0xFFF);
            }
        }
        if mapped && first.is_some() {
            break;
        }
    }
    if let Some((pid, from)) = first {
        let stride = step as u64;
        let skip = src
            .len()
            .saturating_sub(PROBE_BYTES as u64)
            .div_ceil(stride)
            * stride;
        let tail = src.read_up_to(skip, PROBE_BYTES);
        let last = tail
            .chunks_exact(step)
            .rev()
            .filter_map(|raw| packet(part(raw, lead, 188)))
            .find_map(|p| p.clock.filter(|_| p.pid == pid));
        media.seconds = last.map(|last| clock_span(from, last));
        media.estimated = true;
    }
    let kind = if sound && !pictures {
        AssetKind::Audio
    } else {
        AssetKind::Video
    };
    Some(media.apply(AssetInspection::new(
        kind,
        "MPEG transport stream",
        "video/mp2t",
    )))
}

#[cfg(test)]
mod tests {
    use super::super::audio::testkit::*;
    use super::*;

    fn seen(bytes: &[u8]) -> AssetInspection {
        look(inspect, bytes, "").expect("recognised")
    }

    #[track_caller]
    fn check(bytes: &[u8], format: &str, preview: AssetPreview, expected: &[&str]) {
        let found = seen(bytes);
        assert_eq!(found.format, format);
        assert_eq!(found.preview, preview);
        assert_eq!(facts(&found), expected);
        torture(inspect, bytes, "");
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(body);
        out
    }

    fn time(scale: u32, duration: u32) -> Vec<u8> {
        let mut out = vec![0; 12];
        out.extend(scale.to_be_bytes());
        out.extend(duration.to_be_bytes());
        out.resize(32, 0);
        out
    }

    fn track(handler: &[u8; 4], time: &[u8], entry: &[u8], samples: u32, turned: bool) -> Vec<u8> {
        let mut tkhd = vec![0; 84];
        for at in if turned { [44, 52] } else { [40, 56] } {
            tkhd[at + 1] = 1;
        }
        let mut hdlr = vec![0; 8];
        hdlr.extend(handler);
        hdlr.resize(24, 0);
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(entry);
        let mut stsz = vec![0; 8];
        stsz.extend(samples.to_be_bytes());
        let stbl = [bx(b"stsd", &stsd), bx(b"stsz", &stsz)].concat();
        let mdia = [
            bx(b"mdhd", time),
            bx(b"hdlr", &hdlr),
            bx(b"minf", &bx(b"stbl", &stbl)),
        ];
        bx(
            b"trak",
            &[bx(b"tkhd", &tkhd), bx(b"mdia", &mdia.concat())].concat(),
        )
    }

    fn sound_track() -> Vec<u8> {
        let mut entry = vec![0; 16];
        entry.extend([0, 2, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0]);
        // AAC-LC, 96 kHz, mono: both differ from what the entry says.
        let esds = b"\0\0\0\0\x03\x19\0\0\0\x04\x11\x40\x15\0\0\0\0\0\0\0\0\0\0\0\x05\x02\x10\x08";
        entry.extend(bx(b"esds", esds));
        track(
            b"soun",
            &time(96_000, 192_000),
            &bx(b"mp4a", &entry),
            100,
            false,
        )
    }

    fn movie(brand: &[u8; 4], tracks: &[Vec<u8>]) -> Vec<u8> {
        let mut data = vec![0, 0, 0, 1, 0, 0, 0, 0];
        data.extend(b"Trip");
        let mut meta = vec![0; 4];
        meta.extend(bx(b"ilst", &bx(b"\xA9nam", &bx(b"data", &data))));
        let mut moov = bx(b"mvhd", &time(1000, 2000));
        moov.extend(tracks.concat());
        moov.extend(bx(b"udta", &bx(b"meta", &meta)));
        let mut ftyp = brand.to_vec();
        ftyp.extend([0; 4]);
        // The index is after the frames, as cameras write it.
        [
            bx(b"ftyp", &ftyp),
            bx(b"mdat", &[0; 500]),
            bx(b"moov", &moov),
        ]
        .concat()
    }

    fn picture_track(turned: bool) -> Vec<u8> {
        let mut entry = vec![0; 24];
        entry.extend([7, 128, 4, 56]);
        entry.resize(78, 0);
        track(
            b"vide",
            &time(30_000, 60_060),
            &bx(b"avc1", &entry),
            60,
            turned,
        )
    }

    #[test]
    fn mp4_reads_an_index_after_the_frames() {
        check(
            &movie(b"isom", &[picture_track(false), sound_track()]),
            "MP4 video",
            AssetPreview::Video,
            &[
                "Duration: 2.00 s",
                "Dimensions: 1920 × 1080",
                "Frame rate: 29.97 fps",
                "Video codec: H.264",
                "Audio codec: AAC",
                "Sample rate: 96 kHz",
                "Channels: Mono",
                "Title: Trip",
            ],
        );
        let title = bx(b"udta", &bx(b"\xA9nam", b"\0\x04\x55\xC4Reel"));
        let turned = seen(&movie(b"qt  ", &[picture_track(true), title]));
        assert_eq!(facts(&turned).len(), 5);
        assert_eq!(turned.format, "QuickTime movie");
        assert_eq!(facts(&turned)[1], "Dimensions: 1080 × 1920");
    }

    #[test]
    fn mp4_with_only_sound_is_audio() {
        let expected = [
            "Duration: 2.00 s",
            "Codec: AAC",
            "Sample rate: 96 kHz",
            "Channels: Mono",
            "Title: Trip",
        ];
        for (brand, format) in [(b"M4A ", "M4A audio"), (b"isom", "MP4 audio")] {
            let file = movie(brand, &[sound_track()]);
            assert_eq!(seen(&file).kind, AssetKind::Audio);
            check(&file, format, AssetPreview::Audio, &expected);
        }
    }

    /// A sound track whose entry states two channels and `rate`.
    fn sound_entry(kind: &[u8; 4], rate: u16, extra: &[u8]) -> Vec<u8> {
        let mut entry = vec![0; 16];
        entry.extend([0, 2, 0, 16, 0, 0, 0, 0]);
        entry.extend(rate.to_be_bytes());
        entry.extend([0, 0]);
        entry.extend(extra);
        track(b"soun", &time(1000, 2000), &bx(kind, &entry), 100, false)
    }

    /// Sample rate and channels as shown, the channels blank when left out.
    fn heard(track: Vec<u8>) -> (String, String) {
        let found = seen(&movie(b"M4A ", &[track]));
        let fact = |label: &str| {
            let fact = found.facts.iter().find(|f| f.label == label);
            fact.map(|f| f.value.clone()).unwrap_or_default()
        };
        (fact("Sample rate"), fact("Channels"))
    }

    #[test]
    fn he_aac_plays_at_twice_its_core_rate() {
        let aac = |rate: u16, config: &[u8]| {
            let n = config.len() as u8;
            let mut esds = vec![0, 0, 0, 0, 3, 23 + n, 0, 0, 0, 4, 15 + n, 0x40, 0x15];
            esds.extend([0; 11]);
            esds.extend([5, n]);
            esds.extend(config);
            // What follows the configuration is no part of it.
            esds.extend([6, 1, 2]);
            let (rate, channels) = heard(sound_entry(b"mp4a", rate, &bx(b"esds", &esds)));
            format!("{rate}, {channels}")
        };
        // Type 5, 22.05 kHz stereo core, 44.1 kHz output, type 2.
        assert_eq!(aac(22_050, &[0x2B, 0x92, 0x08, 0]), "44.1 kHz, Stereo");
        // Type 29, with a mono core.
        assert_eq!(aac(22_050, &[0xEB, 0x8A, 0x08, 0]), "44.1 kHz, Stereo");
        // Type 2, then the mark, type 5 and the output rate.
        assert_eq!(
            aac(24_000, &[0x13, 0x10, 0x56, 0xE5, 0x98]),
            "48 kHz, Stereo"
        );
        // The same with a mono core and the parametric stereo mark set, clear.
        assert_eq!(
            aac(24_000, &[0x13, 0x08, 0x56, 0xE5, 0x9D, 0x48, 0x80]),
            "48 kHz, Stereo"
        );
        assert_eq!(
            aac(24_000, &[0x13, 0x08, 0x56, 0xE5, 0x9D, 0x48, 0]),
            "48 kHz, Mono"
        );
        // Marked as plain AAC, whatever the entry says.
        assert_eq!(aac(48_000, &[0x13, 0x10, 0x56, 0xE5, 0]), "24 kHz, Stereo");
        // Unmarked: only the entry's doubled rate tells, and nothing tells
        // whether one channel becomes two.
        assert_eq!(aac(48_000, &[0x13, 0x10]), "48 kHz, Stereo");
        assert_eq!(aac(48_000, &[0x13, 0x08]), "48 kHz, ");
        assert_eq!(aac(44_100, &[0x13, 0x08]), "24 kHz, Mono");
        // Zero channels: the layout is inside the sound.
        assert_eq!(aac(24_000, &[0x13, 0x00]), "24 kHz, ");
    }

    #[test]
    fn a_reserved_channel_count_is_not_shown() {
        let channels = |kind: &[u8; 4], extra: &[u8]| heard(sound_entry(kind, 48_000, extra)).1;
        assert_eq!(channels(b"samr", &[]), "Mono");
        assert_eq!(channels(b"sawb", &[]), "Mono");
        // Three front, two back and the low one.
        assert_eq!(
            channels(b"ac-3", &bx(b"dac3", &[0x10, 0x3D, 0xE0])),
            "6 channels"
        );
        assert_eq!(channels(b"ac-3", &bx(b"dac3", &[0x10, 0x08, 0])), "Mono");
        assert_eq!(channels(b"ac-3", &[]), "");
        let dec3 = |dependent: u8| bx(b"dec3", &[0x0C, 0, 0x20, 0x0F, dependent << 1, 0]);
        assert_eq!(channels(b"ec-3", &dec3(0)), "6 channels");
        assert_eq!(channels(b"ec-3", &dec3(1)), "");
    }

    #[test]
    fn a_fragmented_movie_is_not_as_long_as_its_index() {
        // Puts `mvex` first in the index, which is last in the file.
        let with = |mvex: &[u8]| {
            let mut file = movie(b"isom", &[picture_track(false)]);
            let at = file.windows(4).position(|w| w == b"moov").unwrap();
            let mvex = bx(b"mvex", mvex);
            let size = (file.len() - at + 4 + mvex.len()) as u32;
            file[at - 4..at].copy_from_slice(&size.to_be_bytes());
            file.splice(at + 4..at + 4, mvex);
            facts(&seen(&file)).remove(0)
        };
        assert_eq!(with(&bx(b"trex", &[0; 24])), "Dimensions: 1920 × 1080");
        assert_eq!(
            with(&bx(b"mehd", &[0, 0, 0, 0, 0, 0, 0x17, 0x70])),
            "Duration: 6.00 s"
        );
        let long = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x17, 0x70];
        assert_eq!(with(&bx(b"mehd", &long)), "Duration: 6.00 s");
    }

    #[test]
    fn still_pictures_and_bare_letters_are_left_alone() {
        assert!(look(inspect, &movie(b"heic", &[]), "heic").is_none());
        assert!(look(inspect, &movie(b"avif", &[]), "avif").is_none());
        assert!(look(inspect, &bx(b"free", &[0; 100]), "bin").is_none());
    }

    #[test]
    fn a_sparse_giant_is_walked_not_read() {
        // Five gigabytes of frames that would take 1280 of the largest reads.
        struct Sparse {
            front: Vec<u8>,
            back: Vec<u8>,
            gap: u64,
            at: u64,
        }
        impl std::io::Read for Sparse {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                for slot in buf.iter_mut() {
                    let back_at = self.at.saturating_sub(self.front.len() as u64 + self.gap);
                    *slot = if self.at < self.front.len() as u64 {
                        self.front[self.at as usize]
                    } else if self.at >= self.front.len() as u64 + self.gap {
                        self.back.get(back_at as usize).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    self.at += 1;
                }
                Ok(buf.len())
            }
        }
        impl std::io::Seek for Sparse {
            fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
                self.at = match to {
                    std::io::SeekFrom::Start(n) => n,
                    _ => self.front.len() as u64 + self.gap + self.back.len() as u64,
                };
                Ok(self.at)
            }
        }
        let gap = 5u64 << 30;
        let whole = movie(b"isom", &[picture_track(false)]);
        let mut front = whole[..16].to_vec();
        front.extend(1u32.to_be_bytes());
        front.extend(b"mdat");
        front.extend((gap + 16).to_be_bytes());
        let mut file = Sparse {
            front,
            back: whole[16 + 508..].to_vec(),
            gap,
            at: 0,
        };
        let mut source = Source::new(&mut file).unwrap();
        let found = inspect(&mut source, "mp4").unwrap();
        assert_eq!(facts(&found)[1], "Dimensions: 1920 × 1080");
        assert!(source.read_bytes < 100_000);
    }

    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.push(0x40 | (body.len() >> 8) as u8);
        out.push(body.len() as u8);
        out.extend(body);
        out
    }

    fn webm(doc: &[u8], tracks: &[Vec<u8>]) -> Vec<u8> {
        let mut info = el(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
        info.extend(el(&[0x44, 0x89], &2500f64.to_be_bytes()));
        let mut out = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], doc));
        // Unknown length, as a live recorder writes it.
        out.extend([0x18, 0x53, 0x80, 0x67, 0x01]);
        out.extend([0xFF; 7]);
        out.extend(el(&[0xEC], &[0; 40]));
        out.extend(el(&[0x15, 0x49, 0xA9, 0x66], &info));
        out.extend(el(&[0x16, 0x54, 0xAE, 0x6B], &tracks.concat()));
        out.extend([0x1F, 0x43, 0xB6, 0x75, 0x01]);
        out.extend([0xFF; 7]);
        out.extend([0; 40]);
        out
    }

    fn webm_sound() -> Vec<u8> {
        let fields = [el(&[0xB5], &48_000f32.to_be_bytes()), el(&[0x9F], &[2])];
        let entry = [
            el(&[0x83], &[2]),
            el(&[0x86], b"A_OPUS"),
            el(&[0xE1], &fields.concat()),
        ];
        el(&[0xAE], &entry.concat())
    }

    #[test]
    fn webm_and_matroska() {
        let size = [el(&[0xB0], &[2, 128]), el(&[0xBA], &[1, 104])].concat();
        let picture = [
            el(&[0x83], &[1]),
            el(&[0x86], b"V_VP9"),
            el(&[0x23, 0xE3, 0x83], &40_000_000u32.to_be_bytes()),
            el(&[0xE0], &size),
        ];
        let tracks = [el(&[0xAE], &picture.concat()), webm_sound(), webm_sound()];
        let mut expected = vec![
            "Duration: 2.50 s",
            "Dimensions: 640 × 360",
            "Frame rate: 25 fps",
            "Video codec: VP9",
            "Audio codec: Opus",
            "Sample rate: 48 kHz",
            "Channels: Stereo",
        ];
        check(
            &webm(b"webm", &tracks[..2]),
            "WebM video",
            AssetPreview::Video,
            &expected,
        );
        expected.push("Audio tracks: 2");
        check(
            &webm(b"matroska", &tracks),
            "Matroska video",
            AssetPreview::None,
            &expected,
        );
        // The core's rate, then the one it plays at.
        let fields = [
            el(&[0x78, 0xB5], &44_100f32.to_be_bytes()),
            el(&[0xB5], &22_050f32.to_be_bytes()),
        ];
        let aac = [
            el(&[0x83], &[2]),
            el(&[0x86], b"A_AAC"),
            el(&[0xE1], &fields.concat()),
        ];
        let aac = seen(&webm(b"matroska", &[el(&[0xAE], &aac.concat())]));
        assert_eq!(facts(&aac)[2], "Sample rate: 44.1 kHz");
        let sound = seen(&webm(b"webm", &[webm_sound()]));
        assert_eq!(
            (sound.kind, sound.preview),
            (AssetKind::Audio, AssetPreview::Audio)
        );
        assert!(look(inspect, &webm(b"other", &[]), "mkv").is_none());
    }

    fn asf_object(id: &[u8; 16], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u64 + 24).to_le_bytes());
        out.extend(body);
        out
    }

    fn asf_file(streams: &[Vec<u8>]) -> Vec<u8> {
        let mut file = vec![0; 40];
        file.extend(50_000_000u64.to_le_bytes());
        file.extend([0; 8]);
        file.extend(3000u64.to_le_bytes());
        file.extend([0; 16]);
        let mut content = vec![4, 0, 2, 0, 0, 0, 0, 0, 0, 0];
        content.extend(b"H\0i\0A\0");
        let mut body = vec![0; 6];
        body.extend(asf_object(&ASF_FILE, &file));
        body.extend(asf_object(&ASF_CONTENT, &content));
        body.extend(streams.concat());
        asf_object(&ASF_HEADER, &body)
    }

    #[test]
    fn asf_is_audio_or_video_by_its_streams() {
        let mut sound = ASF_AUDIO.to_vec();
        sound.resize(54, 0);
        sound.extend(wave_header(0x161, 2, 44_100, 1, 16));
        let sound = asf_object(&ASF_STREAM, &sound);
        let mut picture = ASF_VIDEO.to_vec();
        picture.resize(54, 0);
        picture.extend(320u32.to_le_bytes());
        picture.extend(240u32.to_le_bytes());
        picture.resize(54 + 11 + 16, 0);
        picture.extend(b"WMV3");
        let picture = asf_object(&ASF_STREAM, &picture);
        check(
            &asf_file(std::slice::from_ref(&sound)),
            "Windows Media audio",
            AssetPreview::None,
            &[
                "Duration: 2.00 s",
                "Codec: Windows Media Audio",
                "Sample rate: 44.1 kHz",
                "Channels: Stereo",
                "Title: Hi",
                "Artist: A",
            ],
        );
        let video = asf_file(&[sound, picture]);
        assert_eq!(seen(&video).kind, AssetKind::Video);
        assert_eq!(
            facts(&seen(&video))[1..3],
            ["Dimensions: 320 × 240", "Video codec: Windows Media Video"]
        );
        torture(inspect, &video, "wmv");
    }

    fn avi_stream(kind: &[u8; 4], format: &[u8]) -> Vec<u8> {
        let mut strh = kind.to_vec();
        strh.resize(20, 0);
        for n in [1u32, 15, 0, 45] {
            strh.extend(n.to_le_bytes());
        }
        strh.resize(56, 0);
        let mut out = b"strl".to_vec();
        out.extend(chunk(b"strh", &strh));
        out.extend(chunk(b"strf", format));
        chunk(b"LIST", &out)
    }

    #[test]
    fn avi_reads_stream_headers() {
        let mut picture = Vec::new();
        for n in [40, 320, (-240i32) as u32, 0] {
            picture.extend(n.to_le_bytes());
        }
        picture.extend(b"XVID");
        picture.resize(40, 0);
        let mut header = b"hdrl".to_vec();
        header.extend(chunk(b"avih", &[0; 56]));
        header.extend(avi_stream(b"vids", &picture));
        header.extend(avi_stream(b"auds", &wave_header(0x55, 1, 22_050, 1, 0)));
        check(
            &riff_file(b"AVI ", &[chunk(b"LIST", &header), chunk(b"LIST", b"movi")]),
            "AVI video",
            AssetPreview::None,
            &[
                "Duration: 3.00 s",
                "Dimensions: 320 × 240",
                "Frame rate: 15 fps",
                "Video codec: MPEG-4",
                "Audio codec: MP3",
                "Sample rate: 22.05 kHz",
                "Channels: Mono",
            ],
        );
    }

    #[test]
    fn flv_reads_its_script_tag() {
        let mut script = b"\x02\0\x0AonMetaData\x08\0\0\0\x05".to_vec();
        for (name, value) in [
            ("duration", 12.0f64),
            ("width", 640.0),
            ("height", 360.0),
            ("framerate", 25.0),
            ("videocodecid", 7.0),
            ("audiocodecid", 10.0),
        ] {
            script.extend([0, name.len() as u8]);
            script.extend(name.bytes());
            script.push(0);
            script.extend(value.to_be_bytes());
        }
        let mut flv = b"FLV\x01\x05\0\0\0\x09\0\0\0\0".to_vec();
        flv.extend((18 << 24 | script.len() as u32).to_be_bytes());
        flv.extend([0; 7]);
        flv.extend(script);
        check(
            &flv,
            "FLV video",
            AssetPreview::None,
            &[
                "Duration: 0:12",
                "Dimensions: 640 × 360",
                "Frame rate: 25 fps",
                "Video codec: H.264",
                "Audio codec: AAC",
            ],
        );
    }

    #[test]
    fn bink_and_smacker() {
        let mut bink = b"BIKi".to_vec();
        for n in [0u32, 60, 0, 60, 1280, 720, 30, 1, 0, 1, 0] {
            bink.extend(n.to_le_bytes());
        }
        bink.extend([0x44, 0xAC, 0, 0x20]);
        check(
            &bink,
            "Bink video",
            AssetPreview::None,
            &[
                "Duration: 2.00 s",
                "Dimensions: 1280 × 720",
                "Frame rate: 30 fps",
                "Sample rate: 44.1 kHz",
                "Channels: Stereo",
                "Audio tracks: 1",
            ],
        );
        assert!(look(inspect, b"BIKE is a word, not a video header at all..", "").is_none());
        let mut smacker = b"SMK2".to_vec();
        for n in [320u32, 200, 30, (-6667i32) as u32] {
            smacker.extend(n.to_le_bytes());
        }
        check(
            &smacker,
            "Smacker video",
            AssetPreview::None,
            &[
                "Duration: 2.00 s",
                "Dimensions: 320 × 200",
                "Frame rate: 15 fps",
            ],
        );
    }

    fn ts_packet(pid: u16, clock: Option<u64>, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x47];
        out.extend((0x4000 | pid).to_be_bytes());
        match clock {
            Some(clock) => {
                out.extend([0x30, 7, 0x10]);
                out.extend(((clock >> 1) as u32).to_be_bytes());
                out.extend([(clock as u8 & 1) << 7, 0]);
            }
            None => out.push(0x10),
        }
        out.extend(payload);
        out.resize(188, 0xFF);
        out
    }

    fn ts() -> Vec<Vec<u8>> {
        let map = [
            2, 0xB0, 23, 0, 1, 0xC1, 0, 0, 0xE1, 0, 0xF0, 0, 0x1B, 0xE1, 0, 0xF0, 0, 0x0F, 0xE1, 1,
            0xF0, 0, 0, 0, 0, 0,
        ];
        let wrap = CLOCK_WRAP - 90_000;
        let mut out = vec![
            ts_packet(
                0,
                None,
                &[0, 0, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, 0xF0, 0, 0, 0, 0, 0],
            ),
            ts_packet(0x1000, None, &[&[0u8][..], &map].concat()),
            ts_packet(0x100, Some(wrap), &[]),
        ];
        out.extend((0..5).map(|_| ts_packet(0x101, None, &[])));
        out.push(ts_packet(0x100, Some(180_000), &[]));
        out
    }

    #[test]
    fn transport_streams_span_a_clock_wrap() {
        let expected = [
            "Duration: about 3.00 s",
            "Video codec: H.264",
            "Audio codec: AAC",
        ];
        check(
            &ts().concat(),
            "MPEG transport stream",
            AssetPreview::None,
            &expected,
        );
        let stamped: Vec<u8> = ts()
            .into_iter()
            .flat_map(|p| [vec![0; 4], p].concat())
            .collect();
        check(
            &stamped,
            "MPEG transport stream",
            AssetPreview::None,
            &expected,
        );
        let mut broken = ts().concat();
        broken[188 * 3] = 0;
        assert!(look(inspect, &broken, "ts").is_none());
    }

    #[test]
    fn program_streams_read_the_sequence_header() {
        let pack = |clock: u64| {
            let mut out = vec![0, 0, 1, 0xBA];
            out.push(0x44 | (clock >> 27) as u8 & 0x38 | (clock >> 28) as u8 & 3);
            out.push((clock >> 20) as u8);
            out.push((clock >> 12) as u8 & 0xF8 | 4 | (clock >> 13) as u8 & 3);
            out.push((clock >> 5) as u8);
            out.push((clock << 3) as u8 | 4);
            out.extend([1, 0, 0, 3, 0xF8]);
            out
        };
        let mut ps = pack(9000);
        let sequence = [
            0, 0, 1, 0xB3, 0x2D, 0x02, 0x40, 0x33, 0xFF, 0xFF, 0xE0, 0x18, 0, 0, 1, 0xB5, 0x14,
        ];
        let packet = |id: u8, body: &[u8]| {
            let mut out = vec![0, 0, 1, id, 0, body.len() as u8 + 3, 0x80, 0, 0];
            out.extend(body);
            out
        };
        ps.extend(packet(0xE0, &sequence));
        let start = ps.clone();
        // Padding with no packet around it, which the walk has to get past.
        ps.extend([0; 40]);
        ps.extend(pack(180_000));
        ps.extend(packet(0xC0, &[0; 8]));
        ps.extend(pack(369_000));
        ps.extend([0; 40]);
        // AC-3 in a private packet, with an audio packet's mark in its data.
        let private = [
            start,
            packet(0xBD, &[0x80, 1, 0, 1, 0, 0, 1, 0xD8, 0x80, 0]),
            pack(369_000),
        ];
        let private = facts(&seen(&private.concat()));
        assert_eq!(private.last().unwrap(), "Video codec: MPEG-2");
        check(
            &ps,
            "MPEG program stream",
            AssetPreview::None,
            &[
                "Duration: about 4.00 s",
                "Dimensions: 720 × 576",
                "Frame rate: 25 fps",
                "Video codec: MPEG-2",
                "Audio codec: MPEG audio",
            ],
        );
        assert_eq!(seen(&sequence).format, "MPEG video stream");
        assert!(look(inspect, &[0, 0, 1, 0xBA, 0, 0, 0, 0, 0, 0], "").is_none());
    }
}
