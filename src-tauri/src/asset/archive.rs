// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Archives and the many formats that are one underneath: Office documents,
//! app packages, editor files. Entries are named, never extracted, and a name
//! is only ever text to show.

use super::field::{u16be, u16le, u32be, u32le, u64be, u64le};
use super::{
    clean_text, AssetEntry, AssetInspection, AssetKind, AssetListing, Source, MAX_ENTRIES,
};
use flate2::read::DeflateDecoder;
use std::io::Read;

/// Entries walked in a format that keeps no count of them.
const MAX_WALK: usize = 4000;
/// Most a compressed stream is inflated to look for a tar inside.
const MAX_INFLATED: usize = 1024 * 1024;
/// Most of a ZIP's central directory, or an index like it, read at once.
const MAX_DIRECTORY: usize = 4 * 1024 * 1024;

pub(super) fn inspect(src: &mut Source, ext: &str) -> Option<AssetInspection> {
    // A disk image begins with whatever its first block is, which can be a
    // bzip2 or XZ stream, so its trailer is looked at first.
    if let Some(a) = dmg(src) {
        return Some(a);
    }
    let head = src.head().to_vec();
    match head.get(..4)? {
        b"PK\x03\x04" | b"PK\x05\x06" | b"PK\x07\x08" => return Some(zip(src, ext)),
        [0x1F, 0x8B, 8, flags] if flags & 0xE0 == 0 => return Some(gzip(src, *flags)),
        [0x28, 0xB5, 0x2F, 0xFD] => return Some(zstd(&head)),
        [0x04, 0x22, 0x4D, 0x18] => return Some(lz4(&head)),
        b"MSCF" => return cab(src, &head),
        [0xED, 0xAB, 0xEE, 0xDB] => return Some(rpm(src, &head)),
        [b'B', b'Z', b'h', b'1'..=b'9'] => return bzip2(&head),
        _ => {}
    }
    if head.starts_with(b"\xFD7zXZ\0") {
        Some(xz(src, &head))
    } else if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Some(seven_zip(src, &head))
    } else if head.starts_with(b"Rar!\x1A\x07\0") {
        Some(rar4(src))
    } else if head.starts_with(b"Rar!\x1A\x07\x01\0") {
        Some(rar5(src))
    } else if head.starts_with(b"!<arch>\n") {
        Some(ar(src))
    } else if head.starts_with(b"encrcdsa") {
        let mut a = archive("Apple disk image", "application/x-apple-diskimage");
        a.fact("Encrypted", "Yes");
        Some(a)
    } else if tar_header(&head) {
        Some(tar(src))
    } else {
        iso(src)
    }
}

fn archive(format: &str, mime: &str) -> AssetInspection {
    AssetInspection::new(AssetKind::Archive, format, mime)
}

fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Entries as they are walked: names up to the limit, then only the count.
#[derive(Default)]
struct Entries {
    names: Vec<AssetEntry>,
    seen: u64,
    bytes: u64,
}

impl Entries {
    fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, name: &[u8], size: Option<u64>) {
        self.seen += 1;
        self.bytes = self.bytes.saturating_add(size.unwrap_or(0));
        if self.names.len() < MAX_ENTRIES {
            self.names.push(AssetEntry {
                name: entry_name(name),
                size_bytes: size,
            });
        }
    }

    /// Adds the listing. `complete` says the walk saw every entry; without it
    /// neither the count nor the sum is the archive's.
    fn finish(self, a: &mut AssetInspection, complete: bool) {
        if complete {
            a.fact("Entries", self.seen.to_string());
            if self.bytes > 0 {
                a.fact("Unpacked size", size_text(self.bytes));
            }
        }
        a.listing = Some(AssetListing {
            truncated: !complete || (self.names.len() as u64) < self.seen,
            total: complete.then_some(self.seen),
            entries: self.names,
        });
    }
}

fn entry_name(raw: &[u8]) -> String {
    // A tail of a name longer than this is never shown.
    let raw = raw.get(..4096).unwrap_or(raw);
    let name = clean_text(&String::from_utf8_lossy(raw));
    if name.is_empty() {
        "(unnamed)".into()
    } else {
        name
    }
}

/// `raw` up to its first NUL.
fn until_nul(raw: &[u8]) -> &[u8] {
    raw.split(|b| *b == 0).next().unwrap_or_default()
}

// ---------------------------------------------------------------- ZIP

struct ZipDirectory {
    start: u64,
    size: u64,
    count: u64,
    comment: Vec<u8>,
}

/// Finds the central directory from the record at the end of the file, which
/// a comment of up to 64 KiB may follow.
fn zip_directory(src: &mut Source) -> Option<ZipDirectory> {
    let tail_start = src.len().saturating_sub(22 + 65_535);
    let tail = src.read_up_to(tail_start, 22 + 65_535);
    // The right record is the one whose comment ends the file; one with bytes
    // after it is second best.
    let mut found = None;
    for at in (0..tail.len().saturating_sub(21)).rev() {
        if tail.get(at..at + 4) != Some(b"PK\x05\x06") {
            continue;
        }
        let end = at + 22 + usize::from(u16le(&tail, at + 20)?);
        if end == tail.len() {
            found = Some(at);
            break;
        }
        if end < tail.len() && found.is_none() {
            found = Some(at);
        }
    }
    let at = found?;
    let comment = usize::from(u16le(&tail, at + 20)?);
    let mut out = ZipDirectory {
        start: u32le(&tail, at + 16)?.into(),
        size: u32le(&tail, at + 12)?.into(),
        count: u16le(&tail, at + 10)?.into(),
        comment: tail.get(at + 22..at + 22 + comment)?.to_vec(),
    };
    let mut end = tail_start + at as u64;
    let locator = end.checked_sub(20).and_then(|pos| src.read_at(pos, 20));
    if let Some(locator) = locator.filter(|l| l.starts_with(b"PK\x06\x07")) {
        let pos = u64le(&locator, 8)?;
        let record = src.read_at(pos, 56)?;
        if record.starts_with(b"PK\x06\x06") {
            out.count = u64le(&record, 32)?;
            out.size = u64le(&record, 40)?;
            out.start = u64le(&record, 48)?;
            end = pos;
        }
    }
    // Something put in front of the archive leaves every offset short, but the
    // directory still ends where the closing record begins.
    if out.count > 0 && src.read_at(out.start, 4).as_deref() != Some(b"PK\x01\x02") {
        out.start = end.checked_sub(out.size)?;
    }
    Some(out)
}

fn zip(src: &mut Source, ext: &str) -> AssetInspection {
    let Some(dir) = zip_directory(src) else {
        return archive("ZIP archive", "application/zip");
    };
    let want = usize::try_from(dir.size).unwrap_or(MAX_DIRECTORY);
    let raw = src.read_up_to(dir.start, want.min(MAX_DIRECTORY));
    let mut names: Vec<&[u8]> = Vec::new();
    let mut entries = Entries::new();
    let (mut encrypted, mut at) = (0u64, 0usize);
    while let Some(fixed) = raw
        .get(at..at + 46)
        .filter(|f| f.starts_with(b"PK\x01\x02"))
    {
        let len = |field| usize::from(u16le(fixed, field).unwrap_or(0));
        let (name_len, extra_len, comment_len) = (len(28), len(30), len(32));
        let Some(name) = raw.get(at + 46..at + 46 + name_len) else {
            break;
        };
        let extra = raw.get(at + 46 + name_len..at + 46 + name_len + extra_len);
        let mut size = u32le(fixed, 24).map(u64::from);
        if size == Some(u32::MAX.into()) {
            size = extra.and_then(zip64_size);
        }
        entries.push(name, size.filter(|_| !name.ends_with(b"/")));
        encrypted += u64::from(len(8) & 1 == 1);
        names.push(name);
        at += 46 + name_len + extra_len + comment_len;
    }
    let complete = at as u64 == dir.size;
    let mut a = zip_kind(src, &names, ext);
    let seen = entries.seen;
    entries.finish(&mut a, complete);
    if let Some(listing) = a.listing.as_mut().filter(|_| !complete) {
        // A stated count already passed by the walk is not the count.
        listing.total = Some(dir.count).filter(|count| *count >= seen);
    }
    if encrypted > 0 {
        a.fact("Encrypted entries", encrypted.to_string());
    }
    a.fact("Comment", String::from_utf8_lossy(&dir.comment));
    a
}

/// The real size of a ZIP64 entry, first in extra field 1.
fn zip64_size(mut extra: &[u8]) -> Option<u64> {
    loop {
        let len = usize::from(u16le(extra, 2)?);
        if u16le(extra, 0)? == 1 {
            return u64le(extra, 4);
        }
        extra = extra.get(4 + len..)?;
    }
}

/// The `mimetype` entry that OpenDocument, EPUB, OpenRaster and Krita store
/// first and uncompressed, so that a reader can find it at a fixed place.
fn zip_mimetype(src: &mut Source) -> Option<Vec<u8>> {
    let head = src.head();
    if head.get(30..38)? != b"mimetype" || u16le(head, 26)? != 8 || u16le(head, 8)? != 0 {
        return None;
    }
    let start = 38 + usize::from(u16le(head, 28)?);
    let raw = head.get(start..)?;
    // The size is zero when it follows the data; the next record ends it then.
    let len = match u32le(head, 22)? {
        0 => raw.windows(2).position(|w| w == b"PK")?,
        n => usize::try_from(n).ok()?,
    };
    Some(raw.get(..len)?.trim_ascii().to_vec())
}

const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";
const ODT: &str = "application/vnd.oasis.opendocument.text";
const ODS: &str = "application/vnd.oasis.opendocument.spreadsheet";
const ODP: &str = "application/vnd.oasis.opendocument.presentation";
const ODG: &str = "application/vnd.oasis.opendocument.graphics";
const OTT: &str = "application/vnd.oasis.opendocument.text-template";
const OTS: &str = "application/vnd.oasis.opendocument.spreadsheet-template";
const OTP: &str = "application/vnd.oasis.opendocument.presentation-template";
const OTG: &str = "application/vnd.oasis.opendocument.graphics-template";

/// What the ZIP is for, from the files a reader of that format looks for.
fn zip_kind(src: &mut Source, names: &[&[u8]], ext: &str) -> AssetInspection {
    use AssetKind::{Archive, Data, Document, Game, Image};
    let declared = zip_mimetype(src).and_then(|m| {
        Some(match m.as_slice() {
            b"application/epub+zip" => (Document, "EPUB book", "application/epub+zip"),
            b"image/openraster" => (Image, "OpenRaster image", "image/openraster"),
            b"application/x-krita" | b"application/x-kra" => {
                (Image, "Krita image", "application/x-krita")
            }
            m if m == ODT.as_bytes() => (Document, "OpenDocument text", ODT),
            m if m == ODS.as_bytes() => (Document, "OpenDocument spreadsheet", ODS),
            m if m == ODP.as_bytes() => (Document, "OpenDocument presentation", ODP),
            m if m == ODG.as_bytes() => (Document, "OpenDocument drawing", ODG),
            m if m == OTT.as_bytes() => (Document, "OpenDocument text template", OTT),
            m if m == OTS.as_bytes() => (Document, "OpenDocument spreadsheet template", OTS),
            m if m == OTP.as_bytes() => (Document, "OpenDocument presentation template", OTP),
            m if m == OTG.as_bytes() => (Document, "OpenDocument drawing template", OTG),
            _ => return None,
        })
    });
    let has = |name: &[u8]| names.contains(&name);
    let any = |test: &dyn Fn(&[u8]) -> bool| names.iter().any(|n| test(n));
    let root = |n: &[u8]| !n.contains(&b'/');
    let office = has(b"[Content_Types].xml");
    let mut macros = false;
    let (kind, format, mime) = if let Some(found) = declared {
        found
    } else if office && has(b"word/document.xml") {
        macros = has(b"word/vbaProject.bin");
        (Document, "Word document", DOCX)
    } else if office && (has(b"xl/workbook.xml") || has(b"xl/workbook.bin")) {
        macros = has(b"xl/vbaProject.bin");
        (Document, "Excel workbook", XLSX)
    } else if office && has(b"ppt/presentation.xml") {
        macros = has(b"ppt/vbaProject.bin");
        (Document, "PowerPoint presentation", PPTX)
    } else if office && has(b"visio/document.xml") {
        (
            Document,
            "Visio drawing",
            "application/vnd.ms-visio.drawing",
        )
    } else if has(b"extension.vsixmanifest") {
        (Archive, "Visual Studio extension", "application/vsix")
    } else if office && any(&|n| root(n) && n.ends_with(b".nuspec")) {
        (Archive, "NuGet package", "application/zip")
    } else if has(b"AndroidManifest.xml") && has(b"classes.jar") {
        (Archive, "Android library", "application/zip")
    } else if has(b"AndroidManifest.xml")
        && (has(b"classes.dex")
            || has(b"resources.arsc")
            // A split for one processor holds nothing but its libraries.
            || ext == "apk"
            || any(&|n| n.starts_with(b"lib/") && n.ends_with(b".so")))
    {
        (
            Archive,
            "Android app",
            "application/vnd.android.package-archive",
        )
    } else if has(b"BundleConfig.pb") && has(b"base/manifest/AndroidManifest.xml") {
        (Archive, "Android app bundle", "application/zip")
    } else if (has(b"manifest.json") || has(b"toc.pb"))
        && matches!(ext, "xapk" | "apks" | "apkm")
        && any(&|n| n.ends_with(b".apk"))
    {
        (Archive, "Android split app", "application/zip")
    } else if any(&|n| n.starts_with(b"Payload/") && n.ends_with(b".app/Info.plist")) {
        (Archive, "iOS app", "application/zip")
    } else if python_wheel(names, ext) {
        (Archive, "Python wheel", "application/zip")
    } else if has(b"WEB-INF/web.xml") {
        (Archive, "Java web archive", "application/java-archive")
    } else if has(b"META-INF/MANIFEST.MF") {
        (Archive, "Java archive", "application/java-archive")
    } else if has(b"document.json") && has(b"meta.json") && any(&|n| n.starts_with(b"pages/")) {
        (Image, "Sketch document", "application/zip")
    } else if ext == "love" && has(b"main.lua") {
        (Game, "LÖVE game", "application/zip")
    } else if !names.is_empty() && names.iter().all(|n| n.ends_with(b".npy")) {
        (Data, "NumPy archive", "application/zip")
    } else {
        (Archive, "ZIP archive", "application/zip")
    };
    let mut a = AssetInspection::new(kind, format, mime);
    if macros {
        a.fact("Macros", "Yes");
    }
    a
}

/// A wheel has one `.dist-info` folder, at its root. Folders of installed
/// packages, zipped as an AWS Lambda layer or a virtual environment, hold the
/// same files deeper down, several times over or with pip's `INSTALLER` mark.
fn python_wheel(names: &[&[u8]], ext: &str) -> bool {
    let mut found = names
        .iter()
        .filter_map(|n| n.strip_suffix(b"/WHEEL"))
        .filter(|dir| dir.ends_with(b".dist-info") && !dir.contains(&b'/'));
    let (Some(dir), None) = (found.next(), found.next()) else {
        return false;
    };
    let installed = |n: &&[u8]| n.strip_prefix(dir) == Some(b"/INSTALLER");
    ext == "whl" || !names.iter().any(installed)
}

// ---------------------------------------------------------------- TAR

/// Reads `n` bytes at an offset of the archive, from the file or from what was
/// inflated out of it.
type ReadAt<'r> = dyn FnMut(u64, usize) -> Option<Vec<u8>> + 'r;

/// A number field: octal text, or big-endian binary when the top bit is set.
fn tar_number(raw: &[u8]) -> Option<u64> {
    if let [first @ 0x80..=0xFF, rest @ ..] = raw {
        let start = u64::from(first & 0x7F);
        return rest
            .iter()
            .try_fold(start, |v, b| v.checked_mul(256)?.checked_add(u64::from(*b)));
    }
    let text = until_nul(raw).trim_ascii();
    text.iter().try_fold(0u64, |v, b| {
        let digit = b.checked_sub(b'0').filter(|d| *d < 8)?;
        v.checked_mul(8)?.checked_add(digit.into())
    })
}

/// Whether a block is a tar header. Old archives have no signature at all, so
/// the checksum decides; it counts its own field as spaces.
fn tar_header(block: &[u8]) -> bool {
    let Some(block) = block.get(..512) else {
        return false;
    };
    let stated = block.get(148..156).and_then(tar_number);
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(i, b)| u64::from(if (148..156).contains(&i) { b' ' } else { *b }))
        .sum();
    stated == Some(sum) && block.first() != Some(&0)
}

/// One asset of a Unity package, whose folder is named by its identifier.
#[derive(Default)]
struct UnityAsset {
    id: Vec<u8>,
    size: Option<u64>,
    path: Vec<u8>,
}

struct TarSeen {
    entries: Entries,
    complete: bool,
    unity: Vec<UnityAsset>,
}

/// Walks headers from the start. `len` is the archive's length when all of it
/// can be read, which tells an archive with no closing blocks from a cut one.
fn tar_walk(read: &mut ReadAt, len: Option<u64>) -> TarSeen {
    let mut seen = TarSeen {
        entries: Entries::new(),
        complete: false,
        unity: Vec::new(),
    };
    let mut pos = 0u64;
    // A name or size too large for the header comes in an entry before it.
    let (mut long_name, mut long_size) = (None::<Vec<u8>>, None::<u64>);
    for _ in 0..MAX_WALK {
        let Some(block) = read(pos, 512) else {
            seen.complete = len == Some(pos);
            break;
        };
        if block.iter().all(|b| *b == 0) {
            seen.complete = true;
            break;
        }
        if !tar_header(&block) {
            break;
        }
        let kind = block.get(156).copied().unwrap_or(0);
        let Some(mut size) = block.get(124..136).and_then(tar_number) else {
            break;
        };
        let body = pos.saturating_add(512);
        let extension = matches!(kind, b'L' | b'K' | b'x' | b'X' | b'g');
        match kind {
            b'L' => {
                let raw = read(body, size.min(4096) as usize).unwrap_or_default();
                long_name = Some(until_nul(&raw).to_vec());
            }
            b'x' | b'X' => {
                let raw = read(body, size.min(65_536) as usize).unwrap_or_default();
                if let Some(path) = pax_value(&raw, b"path") {
                    long_name = Some(path.to_vec());
                }
                long_size = pax_value(&raw, b"size")
                    .and_then(|v| std::str::from_utf8(v).ok()?.parse().ok());
            }
            _ => {}
        }
        if !extension {
            size = long_size.take().unwrap_or(size);
            let name = long_name.take().unwrap_or_else(|| tar_name(&block));
            let folder = kind == b'5' || name.ends_with(b"/");
            // Links and devices state a size but hold no data.
            if folder || (b'1'..=b'6').contains(&kind) {
                size = 0;
            }
            seen.entries.push(&name, (!folder).then_some(size));
            unity_entry(&mut seen.unity, &name, size, &mut |n| read(body, n));
        }
        let padded = size.checked_next_multiple_of(512);
        let Some(next) = padded.and_then(|n| body.checked_add(n)) else {
            break;
        };
        pos = next;
    }
    seen
}

fn tar_name(block: &[u8]) -> Vec<u8> {
    let field = |from, to| until_nul(block.get(from..to).unwrap_or_default());
    let name = field(0, 100);
    // GNU writes `ustar  ` and uses these bytes for something else.
    let prefix = if block.get(257..263) == Some(b"ustar\0") {
        field(345, 500)
    } else {
        &[]
    };
    if prefix.is_empty() {
        name.to_vec()
    } else {
        [prefix, b"/", name].concat()
    }
}

/// A value from `<length> <key>=<value>\n` records.
fn pax_value<'r>(mut raw: &'r [u8], key: &[u8]) -> Option<&'r [u8]> {
    let mut found = None;
    while let Some(space) = raw.iter().position(|b| *b == b' ') {
        let len: usize = std::str::from_utf8(raw.get(..space)?).ok()?.parse().ok()?;
        let record = raw.get(space + 1..len.checked_sub(1)?)?;
        if let Some(value) = record.strip_prefix(key).and_then(|r| r.strip_prefix(b"=")) {
            found = Some(value);
        }
        raw = raw.get(len..)?;
    }
    found
}

/// Collects `<32 hex digits>/asset` and `<32 hex digits>/pathname`, which is
/// how a `.unitypackage` stores one asset.
fn unity_entry(
    assets: &mut Vec<UnityAsset>,
    name: &[u8],
    size: u64,
    read: &mut dyn FnMut(usize) -> Option<Vec<u8>>,
) {
    let name = name.strip_prefix(b"./").unwrap_or(name);
    let Some((id, [b'/', part @ ..])) = name.split_at_checked(32) else {
        return;
    };
    if !id.iter().all(u8::is_ascii_hexdigit) || !matches!(part, b"asset" | b"pathname") {
        return;
    }
    if assets.last().is_none_or(|a| a.id != id) {
        assets.push(UnityAsset {
            id: id.to_vec(),
            ..UnityAsset::default()
        });
    }
    let Some(asset) = assets.last_mut() else {
        return;
    };
    if part == b"asset" {
        asset.size = Some(size);
    } else {
        let raw = read(size.min(1024) as usize).unwrap_or_default();
        asset.path = raw
            .split(|b| *b == b'\n')
            .next()
            .unwrap_or_default()
            .to_vec();
    }
}

fn tar(src: &mut Source) -> AssetInspection {
    let mut a = archive("Tar archive", "application/x-tar");
    let len = src.len();
    let seen = tar_walk(&mut |at, n| src.read_at(at, n), Some(len));
    seen.entries.finish(&mut a, seen.complete);
    a
}

// ------------------------------------------------- Compressed streams

fn gzip(src: &mut Source, flags: u8) -> AssetInspection {
    let mut a = archive("Gzip file", "application/gzip");
    let raw = src.read_up_to(0, MAX_INFLATED + 64 * 1024);
    let Some((start, name)) = gzip_header(&raw, flags) else {
        return a;
    };
    let mut inflater = DeflateDecoder::new(raw.get(start..).unwrap_or_default());
    let mut out = Vec::new();
    // An error leaves what was inflated before it, which is all this needs.
    let clean = (&mut inflater)
        .take(MAX_INFLATED as u64)
        .read_to_end(&mut out)
        .is_ok();
    let whole = clean && out.len() < MAX_INFLATED;
    if tar_header(&out) {
        let mut read = |at: u64, n: usize| {
            let at = usize::try_from(at).ok()?;
            Some(out.get(at..at.checked_add(n)?)?.to_vec())
        };
        let seen = tar_walk(&mut read, whole.then_some(out.len() as u64));
        a.format = "Gzipped tar archive".into();
        if seen.unity.iter().any(|u| !u.path.is_empty()) {
            a.format = "Unity package".into();
            let mut entries = Entries::new();
            for asset in seen.unity.iter().filter(|u| !u.path.is_empty()) {
                entries.push(&asset.path, asset.size);
            }
            entries.finish(&mut a, seen.complete);
        } else {
            seen.entries.finish(&mut a, seen.complete);
        }
        return a;
    }
    a.fact("Original name", String::from_utf8_lossy(name));
    let end = (start as u64).saturating_add(inflater.total_in());
    if whole && end.saturating_add(8) == src.len() {
        a.fact("Unpacked size", size_text(out.len() as u64));
        return a;
    }
    // The last four bytes are the size modulo 4 GiB of the last member. Data
    // hardly ever grows when compressed, so one smaller than the file has
    // wrapped, or belongs to one member of several, and says nothing.
    let stated = src
        .len()
        .checked_sub(4)
        .and_then(|at| src.read_at(at, 4))
        .and_then(|b| u32le(&b, 0));
    if let Some(stated) = stated.map(u64::from) {
        if stated.saturating_add(stated / 1000 + 64) >= src.len() {
            a.fact(
                "Stated unpacked size",
                format!("{} (modulo 4 GiB)", size_text(stated)),
            );
        }
    }
    a
}

/// Where the compressed data starts, and the name of the original file.
fn gzip_header(raw: &[u8], flags: u8) -> Option<(usize, &[u8])> {
    let mut at = 10usize;
    if flags & 4 != 0 {
        at += 2 + usize::from(u16le(raw, at)?);
    }
    let mut text = |present: bool| -> Option<&[u8]> {
        if !present {
            return Some(&[]);
        }
        let rest = raw.get(at..)?;
        let end = rest.iter().position(|b| *b == 0)?;
        at += end + 1;
        rest.get(..end)
    };
    let name = text(flags & 8 != 0)?;
    text(flags & 16 != 0)?;
    if flags & 2 != 0 {
        at += 2;
    }
    Some((at, name))
}

fn zstd(head: &[u8]) -> AssetInspection {
    let mut a = archive("Zstandard file", "application/zstd");
    let Some(&flags) = head.get(4) else {
        return a;
    };
    let single = flags & 0x20 != 0;
    let dictionary = [0, 1, 2, 4][usize::from(flags & 3)];
    let at = if single { 5 } else { 6 } + dictionary;
    let size = match flags >> 6 {
        0 if single => head.get(at).copied().map(u64::from),
        0 => None,
        1 => u16le(head, at).map(|v| u64::from(v) + 256),
        2 => u32le(head, at).map(u64::from),
        _ => u64le(head, at),
    };
    if let Some(size) = size {
        // Frames can follow one another, and only this one was read.
        a.fact(
            "Unpacked size",
            format!("{} (first frame)", size_text(size)),
        );
    }
    a.fact("Checksum", if flags & 4 != 0 { "Yes" } else { "No" });
    if dictionary > 0 {
        a.fact("Dictionary", "Required");
    }
    a
}

fn lz4(head: &[u8]) -> AssetInspection {
    let mut a = archive("LZ4 file", "application/x-lz4");
    let (Some(&flags), Some(&block)) = (head.get(4), head.get(5)) else {
        return a;
    };
    if flags >> 6 != 1 {
        return a;
    }
    if flags & 8 != 0 {
        if let Some(size) = u64le(head, 6) {
            a.fact(
                "Unpacked size",
                format!("{} (first frame)", size_text(size)),
            );
        }
    }
    a.fact(
        "Block size",
        match block >> 4 & 7 {
            4 => "64 KiB",
            5 => "256 KiB",
            6 => "1 MiB",
            7 => "4 MiB",
            _ => "",
        },
    );
    a.fact("Checksum", if flags & 4 != 0 { "Yes" } else { "No" });
    a
}

fn bzip2(head: &[u8]) -> Option<AssetInspection> {
    // The digits of pi open a block; those of its square root end the stream.
    match head.get(4..10)? {
        b"\x31\x41\x59\x26\x53\x59" | b"\x17\x72\x45\x38\x50\x90" => {}
        _ => return None,
    }
    let mut a = archive("Bzip2 file", "application/x-bzip2");
    let level = head.get(3)?.checked_sub(b'0')?;
    a.fact("Block size", format!("{level}00 kB"));
    Some(a)
}

fn xz(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = archive("XZ file", "application/x-xz");
    if let Some(size) = xz_size(src) {
        a.fact("Unpacked size", size_text(size));
    }
    a.fact(
        "Checksum",
        match head.get(7) {
            Some(0) => "None",
            Some(1) => "CRC-32",
            Some(4) => "CRC-64",
            Some(10) => "SHA-256",
            _ => "",
        },
    );
    a
}

/// The size from the index at the end, only when it describes the whole file:
/// XZ streams can be joined, and the index covers the last one.
fn xz_size(src: &mut Source) -> Option<u64> {
    let footer_at = src.len().checked_sub(12)?;
    let footer = src.read_at(footer_at, 12)?;
    if footer.get(10..)? != b"YZ" {
        return None;
    }
    let index_len = (u64::from(u32le(&footer, 4)?) + 1) * 4;
    let index = src.read_at(
        footer_at.checked_sub(index_len)?,
        usize::try_from(index_len).ok()?,
    )?;
    if index.first() != Some(&0) {
        return None;
    }
    let mut at = 1usize;
    let mut next = || {
        let mut v = 0u64;
        for shift in 0..9 {
            let b = *index.get(at)?;
            at += 1;
            v |= u64::from(b & 0x7F) << (shift * 7);
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    };
    let (mut packed, mut size) = (0u64, 0u64);
    for _ in 0..next()? {
        packed = packed.checked_add(next()?.checked_next_multiple_of(4)?)?;
        size = size.checked_add(next()?)?;
    }
    (packed.checked_add(index_len + 24)? == src.len()).then_some(size)
}

// ----------------------------------------------------- Other archives

fn seven_zip(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = archive("7-Zip archive", "application/x-7z-compressed");
    if let (Some(major), Some(minor)) = (head.get(6), head.get(7)) {
        a.fact("Format version", format!("{major}.{minor}"));
    }
    if let (Some(offset), Some(size)) = (u64le(head, 12), u64le(head, 20)) {
        let want = usize::try_from(size).unwrap_or(0).min(64 * 1024);
        let header = src.read_up_to(offset.saturating_add(32), want);
        // The list of files is itself packed; 06 F1 07 01 is the AES coder.
        let aes = |w: &[u8]| w == [6, 0xF1, 7, 1];
        if header.first() == Some(&0x17) && header.windows(4).any(aes) {
            a.fact("File names", "Encrypted");
        }
    }
    a
}

fn rar_facts(a: &mut AssetInspection, version: &str, solid: bool, volume: bool) {
    a.fact("Format version", version);
    if solid {
        a.fact("Solid", "Yes");
    }
    if volume {
        a.fact("Multi-volume", "Yes");
    }
}

fn rar4(src: &mut Source) -> AssetInspection {
    let mut a = archive("RAR archive", "application/vnd.rar");
    let mut entries = Entries::new();
    let (mut pos, mut complete) = (7u64, false);
    for _ in 0..MAX_WALK {
        if pos == src.len() {
            complete = true;
            break;
        }
        let block = src.read_up_to(pos, 1100);
        let (Some(&kind), Some(flags), Some(size @ 7..)) =
            (block.get(2), u16le(&block, 3), u16le(&block, 5))
        else {
            break;
        };
        let mut data = 0u64;
        match kind {
            // Only the first; a damaged or hostile file can repeat it.
            0x73 if a.facts.is_empty() => {
                rar_facts(&mut a, "4", flags & 8 != 0, flags & 1 != 0);
                if flags & 0x80 != 0 {
                    a.fact("File names", "Encrypted");
                    return a;
                }
            }
            0x7B => {
                complete = true;
                break;
            }
            0x74 | 0x7A => {
                let (Some(packed), Some(unpacked), Some(name_len)) =
                    (u32le(&block, 7), u32le(&block, 11), u16le(&block, 26))
                else {
                    break;
                };
                let (mut high, mut name_at) = ((0, 0), 32);
                if flags & 0x100 != 0 {
                    high = (
                        u32le(&block, 32).unwrap_or(0),
                        u32le(&block, 36).unwrap_or(0),
                    );
                    name_at = 40;
                }
                data = u64::from(high.0) << 32 | u64::from(packed);
                if kind == 0x74 {
                    let raw = block.get(name_at..name_at + usize::from(name_len));
                    let name = rar4_name(raw.unwrap_or_default(), flags & 0x200 != 0);
                    let folder = flags & 0xE0 == 0xE0;
                    let size = u64::from(high.1) << 32 | u64::from(unpacked);
                    entries.push(&name, (!folder).then_some(size));
                }
            }
            _ if flags & 0x8000 != 0 => data = u32le(&block, 7).unwrap_or(0).into(),
            _ => {}
        }
        pos = pos.saturating_add(u64::from(size)).saturating_add(data);
    }
    entries.finish(&mut a, complete);
    a
}

/// A RAR 4 name. A Unicode one follows the plain one after a NUL, packed as
/// two-bit codes: a low byte, one with the shared high byte, both bytes, or a
/// run copied from the plain name. Without the NUL it is UTF-8.
fn rar4_name(raw: &[u8], unicode: bool) -> Vec<u8> {
    let plain = until_nul(raw);
    let packed = raw.get(plain.len() + 1..).unwrap_or_default();
    let Some((&shared, mut rest)) = packed.split_first().filter(|_| unicode) else {
        return plain.to_vec();
    };
    let mut units: Vec<u16> = Vec::new();
    let mut byte = || {
        let (first, left) = rest.split_first()?;
        rest = left;
        Some(*first)
    };
    let (mut codes, mut left) = (0u8, 0u32);
    // The end of the input ends the name, wherever it falls.
    let mut unpack = || -> Option<()> {
        if left == 0 {
            codes = byte()?;
            left = 8;
        }
        left -= 2;
        match codes >> left & 3 {
            0 => units.push(byte()?.into()),
            1 => units.push(u16::from_be_bytes([shared, byte()?])),
            2 => {
                let low = byte()?;
                units.push(u16::from_be_bytes([byte()?, low]));
            }
            _ => {
                let run = byte()?;
                let (high, shift) = if run & 0x80 != 0 {
                    (shared, byte()?)
                } else {
                    (0, 0)
                };
                for _ in 0..usize::from(run & 0x7F) + 2 {
                    let low = plain.get(units.len())?.wrapping_add(shift);
                    units.push(u16::from_be_bytes([high, low]));
                }
            }
        }
        Some(())
    };
    while unpack().is_some() {}
    String::from_utf16_lossy(&units).into_bytes()
}

/// A RAR 5 number: seven bits a byte, lowest first.
fn vint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in 0..9 {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= u64::from(byte & 0x7F) << (shift * 7);
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

struct Rar5Block {
    kind: u64,
    /// Offset in the read buffer of the fields that depend on `kind`.
    body: usize,
    next: u64,
}

fn rar5_block(b: &[u8], pos: u64) -> Option<Rar5Block> {
    let mut at = 4;
    let size = vint(b, &mut at)?;
    let start = at as u64;
    let kind = vint(b, &mut at)?;
    let flags = vint(b, &mut at)?;
    if flags & 1 != 0 {
        vint(b, &mut at)?;
    }
    let data = if flags & 2 != 0 { vint(b, &mut at)? } else { 0 };
    let next = pos
        .checked_add(start)?
        .checked_add(size)?
        .checked_add(data)?;
    Some(Rar5Block {
        kind,
        body: at,
        next,
    })
}

/// The name and size in a RAR 5 file header.
fn rar5_file(b: &[u8], mut at: usize) -> Option<(&[u8], Option<u64>)> {
    let flags = vint(b, &mut at)?;
    let size = vint(b, &mut at)?;
    vint(b, &mut at)?; // attributes
    at += if flags & 2 != 0 { 4 } else { 0 }; // time
    at += if flags & 4 != 0 { 4 } else { 0 }; // checksum
    vint(b, &mut at)?; // compression
    vint(b, &mut at)?; // host system
    let len = usize::try_from(vint(b, &mut at)?).ok()?;
    let name = b.get(at..at.checked_add(len)?)?;
    // Flag 1 is a folder; 8 says the size was not known.
    Some((name, (flags & 9 == 0).then_some(size)))
}

fn rar5(src: &mut Source) -> AssetInspection {
    let mut a = archive("RAR archive", "application/vnd.rar");
    let mut entries = Entries::new();
    let (mut pos, mut complete) = (8u64, false);
    for _ in 0..MAX_WALK {
        let raw = src.read_up_to(pos, 2048);
        let Some(block) = rar5_block(&raw, pos) else {
            break;
        };
        match block.kind {
            // Only the first; a damaged or hostile file can repeat it.
            1 if a.facts.is_empty() => {
                let flags = vint(&raw, &mut { block.body }).unwrap_or(0);
                rar_facts(&mut a, "5", flags & 4 != 0, flags & 1 != 0);
            }
            2 => match rar5_file(&raw, block.body) {
                Some((name, size)) => entries.push(name, size),
                None => break,
            },
            4 => {
                if a.facts.is_empty() {
                    a.fact("Format version", "5");
                }
                a.fact("File names", "Encrypted");
                return a;
            }
            5 => {
                complete = true;
                break;
            }
            _ => {}
        }
        pos = block.next;
    }
    entries.finish(&mut a, complete);
    a
}

fn cab(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if u32le(head, 4)? != 0 {
        return None;
    }
    let mut a = archive("Windows cabinet", "application/vnd.ms-cab-compressed");
    let (Some(files_at), Some(files)) = (u32le(head, 16), u16le(head, 28)) else {
        return Some(a);
    };
    let raw = src.read_up_to(files_at.into(), usize::from(files) * (16 + 256));
    let mut entries = Entries::new();
    let mut at = 0usize;
    for _ in 0..files {
        let Some(name) = raw.get(at + 16..).filter(|r| r.contains(&0)).map(until_nul) else {
            break;
        };
        entries.push(name, u32le(&raw, at).map(u64::from));
        at += 17 + name.len();
    }
    let complete = entries.seen == u64::from(files);
    entries.finish(&mut a, complete);
    if let Some(listing) = &mut a.listing {
        listing.total = Some(files.into());
    }
    if let Some(folders @ 2..) = u16le(head, 26) {
        a.fact("Folders", folders.to_string());
    }
    Some(a)
}

/// The name at `at` in GNU's table of long names. Its length is capped before
/// the end is looked for: every member can point into one table that has none.
fn ar_long_name(table: &[u8], at: u64) -> Option<&[u8]> {
    let rest = table.get(usize::try_from(at).ok()?..)?;
    let rest = rest.get(..4096).unwrap_or(rest);
    let name = rest.split(|b| *b == b'\n').next()?;
    Some(name.strip_suffix(b"/").unwrap_or(name))
}

/// Unix `ar`: static libraries, and the shell of a Debian package.
fn ar(src: &mut Source) -> AssetInspection {
    let mut entries = Entries::new();
    let (mut symbols, mut debian, mut complete) = (false, false, false);
    let mut long_names = Vec::new();
    let mut pos = 8u64;
    for _ in 0..MAX_WALK {
        if pos >= src.len() {
            complete = true;
            break;
        }
        let Some(member) = src.read_at(pos, 60).filter(|m| m.ends_with(b"`\n")) else {
            break;
        };
        let decimal = |raw: &[u8]| -> Option<u64> {
            std::str::from_utf8(raw.trim_ascii()).ok()?.parse().ok()
        };
        let Some(mut size) = member.get(48..58).and_then(decimal) else {
            break;
        };
        let body = pos + 60;
        let next = body.saturating_add(size).saturating_add(size & 1);
        let raw = member.get(..16).unwrap_or_default().trim_ascii_end();
        let name = match raw {
            b"/" | b"/SYM64/" => {
                symbols = true;
                pos = next;
                continue;
            }
            b"//" => {
                long_names = src.read_up_to(body, size.min(MAX_INFLATED as u64) as usize);
                pos = next;
                continue;
            }
            // GNU: an offset into the table of long names.
            [b'/', digits @ ..] => decimal(digits)
                .and_then(|at| ar_long_name(&long_names, at))
                .map(<[u8]>::to_vec)
                .unwrap_or_default(),
            // BSD: the name is the first bytes of the data.
            [b'#', b'1', b'/', digits @ ..] => {
                let len = decimal(digits).unwrap_or(0).min(size);
                size -= len;
                let name = src.read_up_to(body, len.min(4096) as usize);
                until_nul(&name).to_vec()
            }
            _ => raw.strip_suffix(b"/").unwrap_or(raw).to_vec(),
        };
        if name.starts_with(b"__.SYMDEF") {
            symbols = true;
        } else {
            debian |= entries.seen == 0 && name == b"debian-binary";
            entries.push(&name, Some(size));
        }
        pos = next;
    }
    let mut a = if debian {
        archive("Debian package", "application/vnd.debian.binary-package")
    } else if symbols {
        archive("Static library", "application/x-archive")
    } else {
        archive("Ar archive", "application/x-archive")
    };
    entries.finish(&mut a, complete);
    a
}

fn rpm(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = archive("RPM package", "application/x-rpm");
    // The lead is obsolete; it only says where the two headers begin.
    let lead_name = head.get(10..76).map(until_nul).unwrap_or_default();
    let source = u16be(head, 6) == Some(1);
    let tags = rpm_header(src, 96)
        .and_then(|(_, _, end)| rpm_header(src, end.checked_next_multiple_of(8)?));
    if let Some((index, store, _)) = tags {
        let entry = |tag: u32| {
            index
                .as_chunks::<16>()
                .0
                .iter()
                .find(|e| u32be(*e, 0) == Some(tag))
        };
        let text = |tag: u32| {
            let at = u32be(entry(tag)?, 8)? as usize;
            let raw = until_nul(store.get(at..)?);
            Some(String::from_utf8_lossy(raw.get(..4096).unwrap_or(raw)).into_owned())
        };
        a.fact("Name", text(1000).unwrap_or_default());
        if let (Some(version), Some(release)) = (text(1001), text(1002)) {
            a.fact("Version", format!("{version}-{release}"));
        }
        a.fact("Architecture", text(1022).unwrap_or_default());
        a.fact("Summary", text(1004).unwrap_or_default());
        a.fact("Licence", text(1014).unwrap_or_default());
        let size = entry(1009).and_then(|e| u32be(&store, u32be(e, 8)? as usize));
        if let Some(size @ 1..) = size {
            a.fact("Installed size", size_text(size.into()));
        }
    } else {
        a.fact("Name", String::from_utf8_lossy(lead_name));
    }
    if source {
        a.fact("Type", "Source package");
    }
    a
}

/// An RPM header at `pos`: its index, its data, and where it ends.
fn rpm_header(src: &mut Source, pos: u64) -> Option<(Vec<u8>, Vec<u8>, u64)> {
    let intro = src.read_at(pos, 16)?;
    if !intro.starts_with(&[0x8E, 0xAD, 0xE8, 1]) {
        return None;
    }
    let (count, size) = (u32be(&intro, 8)?, u32be(&intro, 12)?);
    let index_len = u64::from(count) * 16;
    let index_at = pos.checked_add(16)?;
    let store_at = index_at.checked_add(index_len)?;
    let index = src.read_at(index_at, usize::try_from(index_len).ok()?)?;
    // The data can hold a list of every file; the names wanted come early.
    let store = src.read_up_to(store_at, size as usize);
    Some((index, store, store_at.checked_add(size.into())?))
}

fn iso(src: &mut Source) -> Option<AssetInspection> {
    let volume = src.read_at(16 * 2048, 2048)?;
    if volume.get(1..7) != Some(b"CD001\x01") {
        return None;
    }
    let mut a = archive("ISO disc image", "application/x-iso9660-image");
    // Usually first, but a boot record may come before the primary volume.
    let (mut primary, mut bootable) = (None, false);
    for sector in 16..32u64 {
        let raw = src.read_up_to(sector * 2048, 2048);
        if raw.get(1..6) != Some(b"CD001") {
            break;
        }
        match raw.first() {
            Some(0) => bootable |= raw.get(7..30) == Some(b"EL TORITO SPECIFICATION"),
            Some(1) if primary.is_none() => primary = Some(raw),
            Some(255) => break,
            _ => {}
        }
    }
    if let Some(primary) = primary {
        let text = |from, to| String::from_utf8_lossy(primary.get(from..to).unwrap_or_default());
        a.fact("Volume name", text(40, 72));
        if let (Some(blocks), Some(block)) = (u32le(&primary, 80), u16le(&primary, 128)) {
            a.fact(
                "Volume size",
                size_text(u64::from(blocks) * u64::from(block)),
            );
        }
        let created = text(813, 821);
        if created.bytes().all(|b| b.is_ascii_digit()) && !created.starts_with("0000") {
            if let (Some(y), Some(m), Some(d)) =
                (created.get(..4), created.get(4..6), created.get(6..8))
            {
                a.fact("Created", format!("{y}-{m}-{d}"));
            }
        }
        a.fact("Made with", text(574, 702));
    }
    if bootable {
        a.fact("Bootable", "Yes");
    }
    Some(a)
}

/// An Apple disk image, known by the 512-byte trailer that ends it.
fn dmg(src: &mut Source) -> Option<AssetInspection> {
    let trailer = src.read_at(src.len().checked_sub(512)?, 512)?;
    if !trailer.starts_with(b"koly") || u32be(&trailer, 8)? != 512 {
        return None;
    }
    let mut a = archive("Apple disk image", "application/x-apple-diskimage");
    if let Some(size) = u64be(&trailer, 492).and_then(|n| n.checked_mul(512)) {
        a.fact("Disk size", size_text(size));
    }
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression, GzBuilder};
    use std::io::{Cursor, Write};

    fn run(bytes: &[u8], ext: &str) -> Option<AssetInspection> {
        let mut file = Cursor::new(bytes.to_vec());
        inspect(&mut Source::new(&mut file).unwrap(), ext)
    }

    /// Format, facts and listing on one line.
    fn seen(bytes: &[u8], ext: &str) -> String {
        let a = run(bytes, ext).expect("recognised");
        let mut out = a.format;
        for f in a.facts {
            out.push_str(&format!("|{}={}", f.label, f.value));
        }
        if let Some(l) = a.listing {
            let cut = if l.truncated { "+" } else { "" };
            let total = l.total.map_or("?".into(), |n| n.to_string());
            out.push_str(&format!("|{total}{cut}:"));
            for e in l.entries {
                match e.size_bytes {
                    Some(n) => out.push_str(&format!(" {}={n}", e.name)),
                    None => out.push_str(&format!(" {}", e.name)),
                }
            }
        }
        out
    }

    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    /// A ZIP of stored entries; `flags` go to every central record.
    fn zip_file(files: &[(&str, &[u8])], comment: &str, flags: u8) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (name, body) in files {
            let size = (body.len() as u32).to_le_bytes();
            let name_len = (name.len() as u16).to_le_bytes();
            let at = (out.len() as u32).to_le_bytes();
            out.extend(cat(&[
                b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0\0\0\0\0",
                &size,
                &size,
                &name_len,
                &[0, 0],
                name.as_bytes(),
                body,
            ]));
            central.extend(cat(&[
                b"PK\x01\x02\x14\0\x14\0",
                &[flags, 0],
                &[0; 10],
                &size,
                &size,
                &name_len,
                &[0; 12],
                &at,
                name.as_bytes(),
            ]));
        }
        let count = (files.len() as u16).to_le_bytes();
        let start = (out.len() as u32).to_le_bytes();
        out.extend(cat(&[
            &central,
            b"PK\x05\x06\0\0\0\0",
            &count,
            &count,
            &(central.len() as u32).to_le_bytes(),
            &start,
            &(comment.len() as u16).to_le_bytes(),
            comment.as_bytes(),
        ]));
        out
    }

    fn tar_entry(name: &str, kind: u8, body: &[u8]) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
        h[148..156].fill(b' ');
        h[156] = kind;
        h[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
        h[154] = 0;
        h.extend(body);
        h.resize(h.len().next_multiple_of(512), 0);
        h
    }

    fn tar_file() -> Vec<u8> {
        cat(&[
            &tar_entry("src/", b'5', &[]),
            &tar_entry("src/main.rs", b'0', b"fn main() {}"),
            &tar_entry("x", b'x', b"20 path=long/name.b\n"),
            &tar_entry("short", b'0', b"1234567"),
            &[0; 1024],
        ])
    }

    fn gz(name: Option<&str>, body: &[u8]) -> Vec<u8> {
        let mut out = match name {
            Some(name) => GzBuilder::new()
                .filename(name)
                .write(Vec::new(), Compression::best()),
            None => GzEncoder::new(Vec::new(), Compression::best()),
        };
        out.write_all(body).unwrap();
        out.finish().unwrap()
    }

    fn unity_file() -> Vec<u8> {
        let id = "0123456789abcdef0123456789abcdef";
        gz(
            None,
            &cat(&[
                &tar_entry(&format!("{id}/"), b'5', &[]),
                &tar_entry(&format!("{id}/asset"), b'0', &[1; 700]),
                &tar_entry(&format!("{id}/asset.meta"), b'0', b"meta"),
                &tar_entry(&format!("{id}/pathname"), b'0', b"Assets/Tree.png\n00"),
                &[0; 1024],
            ]),
        )
    }

    fn rar4_file() -> Vec<u8> {
        let name = b"docs\\a.txt";
        cat(&[
            b"Rar!\x1A\x07\0",
            &[0, 0, 0x73, 8, 0, 13, 0, 0, 0, 0, 0, 0, 0],
            &[0, 0, 0x74, 0, 0x80, 32 + name.len() as u8, 0],
            &[3, 0, 0, 0, 9, 0, 0, 0],
            &[0; 11],
            &[name.len() as u8, 0, 0, 0, 0, 0],
            name,
            &[7, 7, 7],
            &[0, 0, 0x7B, 0, 0x40, 7, 0],
        ])
    }

    fn rar5_file_bytes() -> Vec<u8> {
        let file = cat(&[&[2, 2, 0x81, 0, 0, 0xAC, 0x02, 0, 0, 0, 5], b"a.txt"]);
        // The data size needs two bytes here to cover a long number.
        cat(&[
            b"Rar!\x1A\x07\x01\0",
            &[0, 0, 0, 0, 3, 1, 0, 4],
            &[0, 0, 0, 0, file.len() as u8],
            &file,
            &[9],
            &[0, 0, 0, 0, 3, 5, 0, 0],
        ])
    }

    fn cab_file() -> Vec<u8> {
        cat(&[
            b"MSCF",
            &[0; 12],
            &36u32.to_le_bytes(),
            &[0; 4],
            &[3, 1, 1, 0, 2, 0, 0, 0],
            &[0; 4],
            &cat(&[&10u32.to_le_bytes(), &[0; 12], b"one.dll\0"]),
            &cat(&[&20u32.to_le_bytes(), &[0; 12], b"two.dll\0"]),
        ])
    }

    fn ar_member(name: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!("{name:<48}{:<10}`\n", body.len()).into_bytes();
        out.extend(body);
        if body.len() % 2 == 1 {
            out.push(b'\n');
        }
        out
    }

    fn library_file() -> Vec<u8> {
        cat(&[
            b"!<arch>\n",
            &ar_member("/", b"symbols"),
            &ar_member("//", b"a_rather_long_name.o/\n"),
            &ar_member("/0", b"12345"),
            &ar_member("short.o/", b"12"),
            &ar_member("#1/8", b"bsd.o\0\0\0xyz"),
        ])
    }

    fn rpm_file() -> Vec<u8> {
        let header = |tags: &[(u32, &[u8])]| {
            let (mut index, mut store) = (Vec::new(), Vec::new());
            for (tag, value) in tags {
                index.extend(cat(&[
                    &tag.to_be_bytes(),
                    &6u32.to_be_bytes(),
                    &(store.len() as u32).to_be_bytes(),
                    &1u32.to_be_bytes(),
                ]));
                store.extend(*value);
            }
            cat(&[
                &[0x8E, 0xAD, 0xE8, 1, 0, 0, 0, 0],
                &(tags.len() as u32).to_be_bytes(),
                &(store.len() as u32).to_be_bytes(),
                &index,
                &store,
            ])
        };
        let mut lead = vec![0xED, 0xAB, 0xEE, 0xDB, 3, 0, 0, 0, 0, 1];
        lead.extend(b"probe-1.2-3");
        lead.resize(96, 0);
        lead.extend(header(&[(1000, b"x")]));
        lead.resize(lead.len().next_multiple_of(8), 0);
        lead.extend(header(&[
            (1009, &2048u32.to_be_bytes()),
            (1000, b"probe\0"),
            (1001, b"1.2\0"),
            (1002, b"3\0"),
            (1022, b"x86_64\0"),
        ]));
        lead
    }

    fn iso_file() -> Vec<u8> {
        let mut out = vec![0; 19 * 2048];
        let sector = |n: usize| n * 2048;
        out[sector(16)..sector(16) + 7].copy_from_slice(b"\x01CD001\x01");
        let mut put = |at: usize, v: &[u8]| {
            let at = sector(16) + at;
            out[at..at + v.len()].copy_from_slice(v);
        };
        put(40, b"PROBE_DISC      ");
        put(80, &300u32.to_le_bytes());
        put(128, &2048u16.to_le_bytes());
        put(813, b"20260704");
        out[sector(17)..sector(17) + 30].copy_from_slice(b"\0CD001\x01EL TORITO SPECIFICATION");
        out[sector(18)..sector(18) + 7].copy_from_slice(b"\xFFCD001\x01");
        out
    }

    fn dmg_file() -> Vec<u8> {
        let mut out = cat(&[b"BZh91AY&SY", &[0; 90], b"koly", &4u32.to_be_bytes()]);
        out.extend(512u32.to_be_bytes());
        out.resize(100 + 492, 0);
        out.extend(4096u64.to_be_bytes());
        out.resize(612, 0);
        out
    }

    /// One block of 5000 bytes that takes 41 in the file.
    fn xz_file() -> Vec<u8> {
        cat(&[
            b"\xFD7zXZ\0\0\x04\0\0\0\0",
            &[1; 44],
            &[0, 1, 41, 0x88, 0x27, 0, 0, 0, 0, 0, 0, 0],
            &[0, 0, 0, 0, 2, 0, 0, 0, 0, 4],
            b"YZ",
        ])
    }

    fn zstd_file() -> Vec<u8> {
        cat(&[
            &[0x28, 0xB5, 0x2F, 0xFD, 0x64],
            &1744u16.to_le_bytes(),
            &[0; 9],
        ])
    }

    fn lz4_file() -> Vec<u8> {
        cat(&[
            &[0x04, 0x22, 0x4D, 0x18, 0x6C, 0x40],
            &3_145_728u64.to_le_bytes(),
            &[0; 5],
        ])
    }

    fn seven_zip_file() -> Vec<u8> {
        cat(&[
            b"7z\xBC\xAF\x27\x1C\0\x04\0\0\0\0",
            &2u64.to_le_bytes(),
            &8u64.to_le_bytes(),
            &[0; 4],
            &[9, 9],
            &[0x17, 6, 0x24, 6, 0xF1, 7, 1, 0],
        ])
    }

    #[test]
    fn a_plain_zip_lists_its_entries() {
        let files: [(&str, &[u8]); 3] = [("a.txt", b"hello"), ("d/", b""), ("d/b.bin", b"12")];
        assert_eq!(
            seen(&zip_file(&files, "a note", 0), "zip"),
            "ZIP archive|Entries=3|Unpacked size=7 B|Comment=a note|3: a.txt=5 d/ d/b.bin=2"
        );
        assert!(seen(&zip_file(&files, "", 1), "").contains("|Encrypted entries=3|"));
        assert_eq!(seen(&zip_file(&[], "", 0), ""), "ZIP archive|Entries=0|0:");
        // A cut file has no closing record, so nothing is claimed about it.
        assert_eq!(seen(&zip_file(&files, "", 0)[..60], ""), "ZIP archive");
    }

    #[test]
    fn a_long_zip_keeps_the_real_count() {
        let names: Vec<String> = (0..MAX_ENTRIES + 7).map(|i| format!("f{i}")).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
        let listing = run(&zip_file(&files, "", 0), "").unwrap().listing.unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert_eq!((listing.total, listing.truncated), (Some(507), true));
    }

    #[test]
    fn a_walk_that_stops_early_claims_no_total() {
        let one = tar_entry("f", b'0', b"");
        let tar = one.repeat(MAX_WALK + 10);
        let listing = run(&tar, "tar").unwrap().listing.unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert_eq!((listing.total, listing.truncated), (None, true));
        // Walked to the end, the count is exact though the names are cut.
        let listing = run(&one.repeat(600), "tar").unwrap().listing.unwrap();
        assert_eq!((listing.total, listing.truncated), (Some(600), true));
        // A cut ZIP directory still has the count its closing record states,
        // unless the walk has already found more than that.
        let mut zip = zip_file(&[("a", b""), ("b", b""), ("c", b"")], "", 0);
        let end = zip.len() - 22;
        let size = zip[end + 12];
        zip[end + 12] = size + 1;
        zip[end + 10] = 9;
        assert!(seen(&zip, "").ends_with("|9+: a=0 b=0 c=0"));
        zip[end + 10] = 2;
        assert!(seen(&zip, "").ends_with("|?+: a=0 b=0 c=0"));
    }

    #[test]
    fn zip64_records_are_followed() {
        let mut file = zip_file(&[("a", b"xyz")], "", 0);
        let end = file.len() - 22;
        let start = end - 47;
        let closing = cat(&[b"PK\x05\x06\0\0\0\0", &[0xFF; 12], &[0, 0]]);
        file.truncate(end);
        file.extend(cat(&[
            b"PK\x06\x06",
            &44u64.to_le_bytes(),
            &[0; 12],
            &1u64.to_le_bytes(),
            &1u64.to_le_bytes(),
            &47u64.to_le_bytes(),
            &(start as u64).to_le_bytes(),
            b"PK\x06\x07\0\0\0\0",
            &(end as u64).to_le_bytes(),
            &[1, 0, 0, 0],
            &closing,
        ]));
        assert_eq!(
            seen(&file, ""),
            "ZIP archive|Entries=1|Unpacked size=3 B|1: a=3"
        );
        assert_eq!(
            zip64_size(&[9, 0, 1, 0, 0, 1, 0, 8, 0, 5, 0, 0, 0, 0, 0, 0, 0]),
            Some(5)
        );
    }

    #[test]
    fn zip_formats_are_told_by_what_they_hold() {
        let types = "[Content_Types].xml";
        let cases: [(&[&str], &str, &str, AssetKind); 19] = [
            (
                &[types, "word/document.xml"],
                "",
                "Word document",
                AssetKind::Document,
            ),
            (
                &[types, "xl/workbook.xml"],
                "",
                "Excel workbook",
                AssetKind::Document,
            ),
            (
                &[types, "ppt/presentation.xml"],
                "",
                "PowerPoint presentation",
                AssetKind::Document,
            ),
            (
                &[types, "extension.vsixmanifest"],
                "",
                "Visual Studio extension",
                AssetKind::Archive,
            ),
            (
                &[types, "Probe.nuspec"],
                "",
                "NuGet package",
                AssetKind::Archive,
            ),
            (
                &["AndroidManifest.xml", "classes.dex", "META-INF/MANIFEST.MF"],
                "",
                "Android app",
                AssetKind::Archive,
            ),
            (
                &[
                    "AndroidManifest.xml",
                    "lib/arm64-v8a/libx.so",
                    "META-INF/MANIFEST.MF",
                ],
                "",
                "Android app",
                AssetKind::Archive,
            ),
            (
                &["AndroidManifest.xml", "META-INF/MANIFEST.MF"],
                "apk",
                "Android app",
                AssetKind::Archive,
            ),
            (
                &["BundleConfig.pb", "base/manifest/AndroidManifest.xml"],
                "",
                "Android app bundle",
                AssetKind::Archive,
            ),
            (
                &["manifest.json", "base.apk"],
                "xapk",
                "Android split app",
                AssetKind::Archive,
            ),
            (
                &["Payload/P.app/Info.plist"],
                "",
                "iOS app",
                AssetKind::Archive,
            ),
            (
                &["p-1.dist-info/WHEEL"],
                "",
                "Python wheel",
                AssetKind::Archive,
            ),
            (
                &["python/p-1.dist-info/WHEEL"],
                "",
                "ZIP archive",
                AssetKind::Archive,
            ),
            (
                &["p-1.dist-info/WHEEL", "p-1.dist-info/INSTALLER"],
                "zip",
                "ZIP archive",
                AssetKind::Archive,
            ),
            (
                &["p-1.dist-info/WHEEL", "q-1.dist-info/WHEEL"],
                "zip",
                "ZIP archive",
                AssetKind::Archive,
            ),
            (
                &["META-INF/MANIFEST.MF"],
                "",
                "Java archive",
                AssetKind::Archive,
            ),
            (
                &["document.json", "meta.json", "pages/1.json"],
                "",
                "Sketch document",
                AssetKind::Image,
            ),
            (&["main.lua"], "love", "LÖVE game", AssetKind::Game),
            (
                &["word/document.xml"],
                "docx",
                "ZIP archive",
                AssetKind::Archive,
            ),
        ];
        for (names, ext, format, kind) in cases {
            let files: Vec<(&str, &[u8])> = names.iter().map(|n| (*n, &b"x"[..])).collect();
            let a = run(&zip_file(&files, "", 0), ext).unwrap();
            assert_eq!((a.format.as_str(), a.kind), (format, kind), "{names:?}");
        }
        for (mime, format, kind) in [
            ("application/epub+zip", "EPUB book", AssetKind::Document),
            ("application/x-krita", "Krita image", AssetKind::Image),
            ("image/openraster", "OpenRaster image", AssetKind::Image),
            (ODT, "OpenDocument text", AssetKind::Document),
            (OTT, "OpenDocument text template", AssetKind::Document),
            ("text/html", "ZIP archive", AssetKind::Archive),
        ] {
            let a = run(&zip_file(&[("mimetype", mime.as_bytes())], "", 0), "").unwrap();
            assert_eq!((a.format.as_str(), a.kind), (format, kind));
        }
    }

    #[test]
    fn tar_plain_and_gzipped() {
        let tar = tar_file();
        let want = "|Entries=3|Unpacked size=19 B|3: src/ src/main.rs=12 long/name.b=7";
        assert_eq!(seen(&tar, "tar"), format!("Tar archive{want}"));
        assert_eq!(
            seen(&gz(None, &tar), "tgz"),
            format!("Gzipped tar archive{want}")
        );
        assert_eq!(
            seen(&tar[..tar.len() - 1536], ""),
            "Tar archive|?+: src/ src/main.rs=12 long/name.b=7"
        );
        assert_eq!(
            seen(&unity_file(), "unitypackage"),
            "Unity package|Entries=1|Unpacked size=700 B|1: Assets/Tree.png=700"
        );
    }

    #[test]
    fn a_tar_past_the_inflate_limit_is_marked_cut() {
        let big = cat(&[
            &tar_entry("big.bin", b'0', &vec![0; MAX_INFLATED]),
            &tar_entry("after", b'0', b"x"),
        ]);
        assert_eq!(
            seen(&gz(None, &big), ""),
            format!("Gzipped tar archive|?+: big.bin={MAX_INFLATED}")
        );
    }

    #[test]
    fn compressed_streams() {
        assert_eq!(
            seen(&gz(Some("notes.txt"), &[b'a'; 3000]), "gz"),
            "Gzip file|Original name=notes.txt|Unpacked size=2.9 KiB"
        );
        let big = vec![0; 2 * MAX_INFLATED];
        assert_eq!(
            seen(&gz(None, &big), "gz"),
            "Gzip file|Stated unpacked size=2.0 MiB (modulo 4 GiB)"
        );
        assert_eq!(
            seen(&xz_file(), ""),
            "XZ file|Unpacked size=4.9 KiB|Checksum=CRC-64"
        );
        // Two joined streams: the last index does not describe the first.
        assert_eq!(
            seen(&cat(&[&xz_file(), &xz_file()]), ""),
            "XZ file|Checksum=CRC-64"
        );
        assert_eq!(
            seen(&zstd_file(), ""),
            "Zstandard file|Unpacked size=2.0 KiB (first frame)|Checksum=Yes"
        );
        assert_eq!(
            seen(&lz4_file(), ""),
            "LZ4 file|Unpacked size=3.0 MiB (first frame)|Block size=64 KiB|Checksum=Yes"
        );
        assert_eq!(
            seen(b"BZh91AY&SY\0\0\0\0", ""),
            "Bzip2 file|Block size=900 kB"
        );
    }

    #[test]
    fn other_archives() {
        assert_eq!(
            seen(&rar4_file(), ""),
            "RAR archive|Format version=4|Solid=Yes|Entries=1|Unpacked size=9 B|1: docs\\a.txt=9"
        );
        assert_eq!(
            seen(&rar5_file_bytes(), ""),
            "RAR archive|Format version=5|Solid=Yes|Entries=1|Unpacked size=300 B|1: a.txt=300"
        );
        assert_eq!(
            seen(&cab_file(), ""),
            "Windows cabinet|Entries=2|Unpacked size=30 B|2: one.dll=10 two.dll=20"
        );
        assert_eq!(
            seen(&library_file(), ""),
            "Static library|Entries=3|Unpacked size=10 B|3: a_rather_long_name.o=5 short.o=2 bsd.o=3"
        );
        let deb = cat(&[b"!<arch>\n", &ar_member("debian-binary", b"2.0\n")]);
        assert_eq!(
            seen(&deb, ""),
            "Debian package|Entries=1|Unpacked size=4 B|1: debian-binary=4"
        );
        assert_eq!(
            seen(&rpm_file(), ""),
            "RPM package|Name=probe|Version=1.2-3|Architecture=x86_64|Installed size=2.0 KiB"
        );
        assert_eq!(
            seen(&seven_zip_file(), ""),
            "7-Zip archive|Format version=0.4|File names=Encrypted"
        );
    }

    #[test]
    fn repeated_rar_headers_state_their_facts_once() {
        let file = rar4_file();
        let main = &file[7..7 + usize::from(u16le(&file, 12).unwrap())];
        let many = cat(&[&file[..7], &main.repeat(50), &file[7 + main.len()..]]);
        assert_eq!(seen(&many, ""), seen(&file, ""));
        let file = rar5_file_bytes();
        let end = rar5_block(&file[8..], 8).unwrap().next as usize;
        let many = cat(&[&file[..8], &file[8..end].repeat(50), &file[end..]]);
        assert_eq!(seen(&many, ""), seen(&file, ""));
    }

    #[test]
    fn a_long_name_table_without_line_ends_is_not_copied_whole() {
        assert_eq!(ar_long_name(b"a/\nbb.o/\nc", 3), Some(&b"bb.o"[..]));
        assert_eq!(ar_long_name(&[b'x'; 10_000], 1).unwrap().len(), 4096);
        assert_eq!(ar_long_name(b"a/\n", 9), None);
    }

    #[test]
    fn rar4_unicode_names() {
        assert_eq!(rar4_name(b"a.txt", false), b"a.txt");
        // Two letters with the shared high byte, one of its own, then a run.
        let raw = b"???.txt\0\x04\x5B\x30\x31\x3A\x30\x02";
        assert_eq!(rar4_name(raw, true), "аб\u{303A}.txt".as_bytes());
    }

    #[test]
    fn disc_images() {
        assert_eq!(
            seen(&iso_file(), "iso"),
            "ISO disc image|Volume name=PROBE_DISC|Volume size=600.0 KiB|Created=2026-07-04|Bootable=Yes"
        );
        assert_eq!(seen(&dmg_file(), ""), "Apple disk image|Disk size=2.0 MiB");
    }

    #[test]
    fn unrelated_bytes_are_not_archives() {
        for bytes in [
            &b""[..],
            &[0; 40_000],
            &[0xFF; 1024],
            b"PKzip is a name",
            b"BZh9 but no block",
            b"MSCFxxxx",
            &[0x1F, 0x8B, 8, 0xFF, 0, 0],
        ] {
            assert!(run(bytes, "zip").is_none());
        }
    }

    #[test]
    fn damage_never_panics() {
        let files = [
            zip_file(&[("mimetype", ODT.as_bytes()), ("a", b"x")], "note", 0),
            tar_file(),
            gz(Some("n"), &tar_file()),
            unity_file(),
            rar4_file(),
            rar5_file_bytes(),
            cab_file(),
            library_file(),
            rpm_file(),
            iso_file(),
            dmg_file(),
            xz_file(),
            zstd_file(),
            lz4_file(),
            seven_zip_file(),
        ];
        let mut seed = 0x9E37_79B9u32;
        for file in files {
            // The disc image is mostly zeros; its ends are what is parsed.
            for n in (0..file.len()).filter(|n| *n < 4096 || n % 97 == 0) {
                run(&file[..n], "");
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
                run(&bad, "");
            }
        }
    }
}
