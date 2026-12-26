// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! 3D models, game packages and levels, and console ROM images.
//!
//! Several of these formats have a weak signature or none. Those are claimed
//! only when their header also agrees with itself or with the length of the
//! file, because calling an unrelated binary a game is worse than calling it
//! binary.

use super::{
    clean_text, duration_text, field, AssetEntry, AssetInspection, AssetKind, AssetListing, Source,
    MAX_ENTRIES,
};
use std::io::Read;

/// Directory bytes read for one listing.
const MAX_DIRECTORY: usize = 4 * 1024 * 1024;

pub(super) fn inspect(src: &mut Source, ext: &str) -> Option<AssetInspection> {
    type Parser = fn(&mut Source, &[u8], &str) -> Option<AssetInspection>;
    // Signatures first; what needs the extension or arithmetic comes last.
    const PARSERS: [Parser; 31] = [
        glb,
        fbx,
        ply,
        blend,
        quake_model,
        studio_model,
        godot_pack,
        godot_resource,
        unity_bundle,
        unreal_package,
        id_bsp,
        valve_bsp,
        quake_pak,
        doom_wad,
        valve_vpk,
        bethesda_bsa,
        bethesda_ba2,
        mpq,
        renpy,
        gamemaker,
        rpg_maker,
        aseprite,
        nes,
        game_boy,
        game_boy_advance,
        nintendo_ds,
        nintendo_64,
        mega_drive,
        unity_serialized,
        max_3ds,
        weak,
    ];
    let head = src.head().to_vec();
    PARSERS.iter().find_map(|parser| parser(src, &head, ext))
}

/// Formats recognised by a length, a footer or an extension.
fn weak(src: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    stl(src, head)
        .or_else(|| unreal_pak(src))
        .or_else(|| snes(src, ext))
}

fn game(format: impl Into<String>, mime: &str) -> AssetInspection {
    AssetInspection::new(AssetKind::Game, format, mime)
}

fn model(format: impl Into<String>, mime: &str) -> AssetInspection {
    AssetInspection::new(AssetKind::Model, format, mime)
}

fn number(info: &mut AssetInspection, label: &str, value: Option<impl ToString>) {
    if let Some(value) = value {
        info.fact(label, value.to_string());
    }
}

/// The text before the first NUL, or all of it.
fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    clean_text(&String::from_utf8_lossy(bytes.get(..end).unwrap_or(bytes)))
}

/// A fixed-width ASCII field, runs of padding collapsed; empty when it holds
/// anything else, as damaged and non-Latin titles do.
fn ascii(bytes: &[u8]) -> String {
    let text = text(bytes);
    if !text.chars().all(|c| c == ' ' || c.is_ascii_graphic()) {
        return String::new();
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `512 KB`, `4 MB`.
fn size_text(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * KB;
    match bytes {
        n if n >= MB && n % MB == 0 => format!("{} MB", n / MB),
        n if n >= KB && n % KB == 0 => format!("{} KB", n / KB),
        n => format!("{n} bytes"),
    }
}

/// Collects entries up to the cap and goes on counting.
#[derive(Default)]
struct Lister {
    entries: Vec<AssetEntry>,
    seen: u64,
}

impl Lister {
    fn add(&mut self, name: &str, size: Option<u64>) {
        self.seen += 1;
        if self.entries.len() < MAX_ENTRIES {
            self.entries.push(AssetEntry {
                name: clean_text(name),
                size_bytes: size,
            });
        }
    }

    /// `total` is the count from the header, or from a directory read to its
    /// end; `None` when neither is there.
    fn finish(self, total: Option<u64>) -> AssetListing {
        let total = total.map(|n| n.max(self.seen));
        AssetListing {
            truncated: total.is_none_or(|n| (self.entries.len() as u64) < n),
            entries: self.entries,
            total,
        }
    }
}

/// Reads forward through a header or a directory already in memory.
struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8], at: usize) -> Self {
        Self { data, at }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let taken = self.data.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    fn u16le(&mut self) -> Option<u16> {
        field::u16le(self.take(2)?, 0)
    }

    fn u32le(&mut self) -> Option<u32> {
        field::u32le(self.take(4)?, 0)
    }

    fn u64le(&mut self) -> Option<u64> {
        field::u64le(self.take(8)?, 0)
    }

    /// Bytes before the next NUL, which is consumed too.
    fn until_nul(&mut self) -> Option<&'a [u8]> {
        let rest = self.data.get(self.at..)?;
        let end = rest.iter().position(|&b| b == 0)?;
        self.at += end + 1;
        rest.get(..end)
    }
}

// ---- 3D models ----

fn glb(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(b"glTF") {
        return None;
    }
    let mut info = model("glTF binary model", "model/gltf-binary");
    let version = field::u32le(head, 4);
    let json = match (version, field::u32le(head, 12)) {
        (Some(2), Some(len)) if head.get(16..20) == Some(b"JSON") => usize::try_from(len)
            .ok()
            .and_then(|len| src.read_at(20, len)),
        _ => None,
    };
    let outline = json.as_deref().and_then(gltf_outline);
    let Some(outline) = outline else {
        number(&mut info, "glTF version", version);
        return Some(info);
    };
    info.fact(
        "glTF version",
        if outline.version.is_empty() {
            "2.0"
        } else {
            &outline.version
        },
    );
    info.fact("Generator", outline.generator);
    for (label, count) in GLTF_COUNTS.iter().zip(outline.counts) {
        if count > 0 {
            info.fact(label.1, count.to_string());
        }
    }
    Some(info)
}

const GLTF_COUNTS: [(&[u8], &str); 5] = [
    (b"meshes", "Meshes"),
    (b"materials", "Materials"),
    (b"textures", "Textures"),
    (b"animations", "Animations"),
    (b"nodes", "Nodes"),
];

#[derive(Default)]
struct GltfOutline {
    version: String,
    generator: String,
    counts: [u64; 5],
}

/// Counts the elements of a glTF document's top-level arrays.
///
/// It tracks only strings, brackets and depth, which is enough for that and
/// needs no tree in memory. Anything unbalanced yields nothing, so a damaged
/// document cannot produce a wrong count.
fn gltf_outline(json: &[u8]) -> Option<GltfOutline> {
    const MAX_DEPTH: usize = 128;
    let mut out = GltfOutline::default();
    let mut open: Vec<u8> = Vec::new();
    // The last string, and the key it became at depths one and two.
    let (mut last, mut section, mut key) = (&b""[..], &b""[..], &b""[..]);
    let (mut commas, mut filled, mut done) = (0u64, false, false);
    let mut at = 0;
    while let Some(&byte) = json.get(at) {
        at += 1;
        if byte.is_ascii_whitespace() || (done && byte == 0) {
            continue;
        }
        if done || (open.is_empty() && byte != b'{') {
            return None;
        }
        let depth = open.len();
        if depth == 2 && byte != b']' && byte != b'}' {
            filled = true;
        }
        match byte {
            b'"' => {
                let start = at;
                loop {
                    match json.get(at)? {
                        b'"' => break,
                        b'\\' => at = at.checked_add(2)?,
                        _ => at += 1,
                    }
                }
                last = json.get(start..at)?;
                at += 1;
                if depth == 2 && section == b"asset" {
                    match key {
                        b"version" => out.version = json_text(last),
                        b"generator" => out.generator = json_text(last),
                        _ => {}
                    }
                }
            }
            b':' if depth == 1 => section = last,
            b':' if depth == 2 => key = last,
            b',' if depth == 1 => section = b"",
            b',' if depth == 2 => {
                commas += 1;
                key = b"";
            }
            b'{' | b'[' => {
                if depth >= MAX_DEPTH {
                    return None;
                }
                open.push(byte);
                if depth == 1 {
                    (commas, filled, key) = (0, false, b"");
                }
            }
            b'}' | b']' => {
                let opener = if byte == b'}' { b'{' } else { b'[' };
                if open.pop() != Some(opener) {
                    return None;
                }
                if depth == 2 && byte == b']' {
                    let names = GLTF_COUNTS.iter().zip(out.counts.iter_mut());
                    for ((name, _), count) in names {
                        if *name == section {
                            *count = if filled { commas + 1 } else { 0 };
                        }
                    }
                }
                done = open.is_empty();
            }
            _ => {}
        }
    }
    done.then_some(out)
}

/// A JSON string body; left out when it needs `\u` decoding.
fn json_text(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    if text.contains("\\u") {
        return String::new();
    }
    text.replace("\\\"", "\"")
        .replace("\\/", "/")
        .replace("\\\\", "\\")
}

/// Binary STL has no signature, but its length follows from its triangle count.
fn stl(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    const BATCH: u64 = 20_000;
    let triangles = u64::from(field::u32le(head, 80)?);
    if triangles == 0 || src.len() != 84 + 50 * triangles {
        return None;
    }
    let coordinate = |raw: &[u8], at: usize| field::u32le(raw, at).map(f32::from_bits);
    // The corners only: some exporters write a NaN normal for an empty facet.
    if !(3..12).all(|i| coordinate(head, 84 + i * 4).is_some_and(f32::is_finite)) {
        return None;
    }
    let mut info = model("STL model", "model/stl");
    info.fact("Triangles", triangles.to_string());

    let (mut low, mut high) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    let mut whole = true;
    let mut done = 0;
    while whole && done < triangles {
        let batch = (triangles - done).min(BATCH);
        // The product is a megabyte at most.
        let Some(raw) = src.read_at(84 + done * 50, (batch * 50) as usize) else {
            whole = false;
            break;
        };
        for triangle in raw.as_chunks::<50>().0 {
            for index in 0..9 {
                let value = coordinate(triangle, 12 + index * 4).unwrap_or(f32::NAN);
                whole &= value.is_finite();
                low[index % 3] = low[index % 3].min(value);
                high[index % 3] = high[index % 3].max(value);
            }
        }
        done += batch;
    }
    if whole {
        let side = |axis: usize| rounded(f64::from(high[axis]) - f64::from(low[axis]));
        // STL stores no unit, so none is shown.
        info.fact("Bounds", format!("{} × {} × {}", side(0), side(1), side(2)));
    }
    // Some exporters fill the unused header with their name.
    info.fact("Header", ascii(head.get(..80).unwrap_or_default()));
    Some(info)
}

/// Three decimals at most, without trailing zeros.
fn rounded(value: f64) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn fbx(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(b"Kaydara FBX Binary  \0") {
        return None;
    }
    let mut info = model("FBX model", "application/vnd.autodesk.fbx");
    if let Some(version @ 1000..=99_999) = field::u32le(head, 23) {
        info.fact(
            "FBX version",
            format!("{}.{}", version / 1000, version / 100 % 10),
        );
    }
    Some(info)
}

fn ply(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(b"ply\n") && !head.starts_with(b"ply\r") {
        return None;
    }
    let mut info = model("PLY model", "application/x-ply");
    let (mut encoding, mut counts, mut comment) = ("", Vec::new(), String::new());
    for line in head.split(|&b| b == b'\n' || b == b'\r').skip(1) {
        let line = String::from_utf8_lossy(line);
        let mut words = line.split_ascii_whitespace();
        match words.next() {
            Some("format") => {
                encoding = match words.next() {
                    Some("binary_little_endian") => "Binary, little-endian",
                    Some("binary_big_endian") => "Binary, big-endian",
                    Some("ascii") => "Text",
                    _ => "",
                }
            }
            Some("element") => {
                let name = words.next().unwrap_or_default().to_string();
                let count = words.next().and_then(|n| n.parse::<u64>().ok());
                counts.push((name, count));
            }
            Some("comment") if comment.is_empty() => {
                comment = words.collect::<Vec<_>>().join(" ");
            }
            Some("end_header") => break,
            _ => {}
        }
    }
    let of = |wanted: &str| counts.iter().find(|(name, _)| name == wanted)?.1;
    number(&mut info, "Vertices", of("vertex"));
    number(&mut info, "Faces", of("face"));
    info.fact("Encoding", encoding);
    info.fact("Comment", comment);
    Some(info)
}

fn blend(_: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    const MIME: &str = "application/x-blender";
    if let Some(version) = blender_version(head) {
        let mut info = model("Blender file", MIME);
        info.fact("Blender version", version);
        return Some(info);
    }
    if !matches!(ext, "blend" | "blend1" | "blend2") {
        return None;
    }
    if head.starts_with(&[0x1F, 0x8B, 8]) {
        // The start of the stream settles whether this really is a scene.
        let mut start = [0; 24];
        let mut stream = flate2::read::GzDecoder::new(head);
        stream.read_exact(&mut start).ok()?;
        let version = blender_version(&start)?;
        let mut info = model("Blender file", MIME);
        info.fact("Blender version", version);
        info.fact("Compression", "Gzip");
        return Some(info);
    }
    if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        let mut info = model("Blender file", MIME);
        info.fact("Compression", "Zstandard");
        return Some(info);
    }
    None
}

/// `BLENDER-v405`, or from version 5 `BLENDER17-01v0500`.
fn blender_version(head: &[u8]) -> Option<String> {
    let rest = head.strip_prefix(b"BLENDER")?;
    let digits = if matches!(rest.first(), Some(b'-' | b'_')) {
        (matches!(rest.get(1), Some(b'v' | b'V'))).then(|| rest.get(2..5))??
    } else {
        (rest.get(..2)? == b"17" && matches!(rest.get(5), Some(b'v' | b'V')))
            .then(|| rest.get(6..10))??
    };
    let version: u32 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    let (major, minor) = (version / 100, version % 100);
    // Before 2.80 the last digit was a sub-version of a two-digit release.
    Some(format!("{major}.{minor:02}")).map(|text| {
        if major >= 3 {
            format!("{major}.{minor}")
        } else {
            text
        }
    })
}

fn quake_model(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let get = |at| field::u32le(head, at);
    match (head.get(..4)?, get(4)?) {
        (b"IDP2", 8) => {
            let mut info = model("Quake II model", "model/x-md2");
            number(&mut info, "Triangles", get(32));
            number(&mut info, "Vertices", get(24));
            number(&mut info, "Frames", get(40));
            number(&mut info, "Skins", get(20));
            if let (Some(w), Some(h)) = (get(8), get(12)) {
                info.fact("Skin size", format!("{w} × {h}"));
            }
            Some(info)
        }
        (b"IDP3", 15) => {
            let mut info = model("Quake III model", "model/x-md3");
            info.fact("Name", text(head.get(8..72).unwrap_or_default()));
            number(&mut info, "Surfaces", get(84));
            number(&mut info, "Frames", get(76));
            number(&mut info, "Tags", get(80));
            Some(info)
        }
        (b"IDPO", 6) => {
            let mut info = model("Quake model", "model/x-mdl");
            number(&mut info, "Triangles", get(64));
            number(&mut info, "Vertices", get(60));
            number(&mut info, "Frames", get(68));
            number(&mut info, "Skins", get(48));
            if let (Some(w), Some(h)) = (get(52), get(56)) {
                info.fact("Skin size", format!("{w} × {h}"));
            }
            Some(info)
        }
        _ => None,
    }
}

fn studio_model(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let get = |at| field::u32le(head, at);
    let sequence = match head.get(..4)? {
        b"IDST" => false,
        b"IDSQ" => true,
        _ => return None,
    };
    let version = get(4)?;
    let (engine, name, fields) = match version {
        10 => (
            "GoldSrc",
            8..72,
            [(140, "Bones"), (164, "Sequences"), (180, "Textures")],
        ),
        44..=49 => (
            "Source",
            12..76,
            [(156, "Bones"), (188, "Sequences"), (204, "Textures")],
        ),
        _ => return None,
    };
    let kind = if sequence { "sequences" } else { "model" };
    let mut info = model(format!("{engine} {kind}"), "model/x-mdl");
    info.fact("Name", text(head.get(name).unwrap_or_default()));
    if !sequence {
        for (at, label) in fields {
            number(&mut info, label, get(at));
        }
    }
    info.fact("Version", version.to_string());
    Some(info)
}

/// The magic is two bytes, so the first chunk must also span the file and hold
/// a chunk that belongs there.
fn max_3ds(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    const MAX_CHUNKS: usize = 4096;
    if !head.starts_with(&[0x4D, 0x4D])
        || u64::from(field::u32le(head, 2)?) != src.len()
        || !matches!(field::u16le(head, 6)?, 0x0002 | 0x3D3D | 0x3D3E)
    {
        return None;
    }
    let mut info = model("3D Studio model", "image/x-3ds");
    let (mut objects, mut materials, mut version) = (0u32, 0u32, None);
    // Offset, and the end of the chunk that holds it. Only the editor chunk is
    // entered, so two levels are enough.
    let mut levels = vec![(6u64, src.len())];
    let mut whole = false;
    for _ in 0..MAX_CHUNKS {
        let Some(&(at, end)) = levels.last() else {
            whole = true;
            break;
        };
        if at >= end {
            levels.pop();
            continue;
        }
        let Some(raw) = src.read_at(at, 6) else { break };
        let (Some(id), Some(len)) = (field::u16le(&raw, 0), field::u32le(&raw, 2)) else {
            break;
        };
        let next = at + u64::from(len);
        if len < 6 || next > end {
            break;
        }
        if let Some(level) = levels.last_mut() {
            level.0 = next;
        }
        match id {
            0x0002 if len == 10 => {
                version = src.read_at(at + 6, 4).and_then(|raw| field::u32le(&raw, 0));
            }
            0x3D3D if levels.len() == 1 => levels.push((at + 6, next)),
            0x4000 => objects += 1,
            0xAFFF => materials += 1,
            _ => {}
        }
    }
    if whole {
        info.fact("Objects", objects.to_string());
        info.fact("Materials", materials.to_string());
    }
    number(&mut info, "Version", version);
    Some(info)
}

// ---- Engines ----

fn godot_pack(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(b"GDPC") {
        return None;
    }
    let get = |at| field::u32le(head, at);
    let mut info = game("Godot package", "application/x-godot-pck");
    let format = get(4);
    if let (Some(major @ 1..=99), Some(minor), Some(patch)) = (get(8), get(12), get(16)) {
        info.fact("Godot version", format!("{major}.{minor}.{patch}"));
    }
    let flags = if format >= Some(2) { get(20) } else { Some(0) };
    let encrypted = flags.is_some_and(|f| f & 1 != 0);
    let directory = match format {
        Some(1) => Some(84),
        Some(2) => Some(96),
        // The directory moved to the end, and its offset into the header.
        Some(3) => field::u64le(head, 32),
        _ => None,
    };
    if let Some(at) = directory {
        let raw = src.read_up_to(at, MAX_DIRECTORY);
        let mut data = Cursor::new(&raw, 0);
        if let Some(files) = data.u32le() {
            info.fact("Files", files.to_string());
            if !encrypted {
                let mut list = Lister::default();
                for _ in 0..files {
                    let Some((name, size)) = godot_entry(&mut data, format >= Some(2)) else {
                        break;
                    };
                    list.add(&name, Some(size));
                }
                info.listing = Some(list.finish(Some(files.into())));
            }
        }
    }
    info.fact("Directory", if encrypted { "Encrypted" } else { "" });
    number(&mut info, "Package format", format);
    Some(info)
}

fn godot_entry(data: &mut Cursor, flags: bool) -> Option<(String, u64)> {
    let len = usize::try_from(data.u32le()?).ok()?;
    let name = text(data.take(len)?);
    let _offset = data.u64le()?;
    let size = data.u64le()?;
    data.take(if flags { 20 } else { 16 })?;
    Some((name, size))
}

/// LabVIEW and others use `RSRC` too, so the header has to hold sane flags and
/// a Godot version.
fn godot_resource(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    const MIME: &str = "application/x-godot-resource";
    if head.starts_with(b"RSCC") {
        let (mode, block) = (field::u32le(head, 4)?, field::u32le(head, 8)?);
        if mode > 4 || !block.is_power_of_two() || !(256..=1 << 24).contains(&block) {
            return None;
        }
        let mut info = game("Godot resource", MIME);
        info.fact(
            "Compression",
            match mode {
                0 => "FastLZ",
                1 => "Deflate",
                2 => "Zstandard",
                3 => "Gzip",
                _ => "Brotli",
            },
        );
        return Some(info);
    }
    if !head.starts_with(b"RSRC") {
        return None;
    }
    let word = match head.get(4..8)? {
        [0, 0, 0, 0] => field::u32le,
        [1, 0, 0, 0] | [0, 0, 0, 1] => field::u32be,
        _ => return None,
    };
    let (major, minor) = (word(head, 12)?, word(head, 16)?);
    if head.get(8..12)?.iter().map(|&b| u32::from(b)).sum::<u32>() > 1
        || !(1..=20).contains(&major)
        || minor > 99
    {
        return None;
    }
    let mut info = game("Godot resource", MIME);
    let name = word(head, 24)
        .and_then(|len| usize::try_from(len).ok())
        .and_then(|len| head.get(28..28usize.checked_add(len)?));
    info.fact("Resource type", ascii(name.unwrap_or_default()));
    info.fact("Godot version", format!("{major}.{minor}"));
    number(&mut info, "Resource format", word(head, 20));
    Some(info)
}

fn unity_bundle(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let kinds: [(&[u8], &str); 4] = [
        (b"UnityFS\0", "UnityFS"),
        (b"UnityWeb\0", "UnityWeb"),
        (b"UnityRaw\0", "UnityRaw"),
        (b"UnityArchive\0", "UnityArchive"),
    ];
    let (signature, kind) = kinds.iter().find(|(magic, _)| head.starts_with(magic))?;
    let mut info = game("Unity asset bundle", "application/vnd.unity");
    let mut data = Cursor::new(head, signature.len() + 4);
    let _player = data.until_nul();
    let engine = data.until_nul().map(ascii).unwrap_or_default();
    info.fact("Unity version", engine);
    info.fact("Container", *kind);
    number(
        &mut info,
        "Bundle format",
        field::u32be(head, signature.len()),
    );
    Some(info)
}

/// Unity's own files have no magic. The header repeats the file length and is
/// followed by an engine version, and both have to hold.
fn unity_serialized(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let format = field::u32be(head, 8)?;
    if !(9..=40).contains(&format) || *head.get(16)? > 1 || head.get(17..20)? != [0; 3] {
        return None;
    }
    let (metadata, size, data, at) = if format >= 22 {
        (
            u64::from(field::u32be(head, 20)?),
            field::u64be(head, 24)?,
            field::u64be(head, 32)?,
            48,
        )
    } else {
        let word = |at| field::u32be(head, at).map(u64::from);
        (word(0)?, word(4)?, word(12)?, 20)
    };
    if size != src.len() || metadata == 0 || metadata > size || data > size {
        return None;
    }
    let version = Cursor::new(head, at).until_nul()?;
    if !is_unity_version(version) {
        return None;
    }
    let mut info = game("Unity serialized file", "application/vnd.unity");
    info.fact("Unity version", ascii(version));
    info.fact("Serialized format", format.to_string());
    Some(info)
}

/// `2021.3.16f1`: three numbers, a release letter and its number.
fn is_unity_version(raw: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let mut parts = text.splitn(3, '.');
    let (Some(major), Some(minor), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let Some(letter) = rest.find(|c: char| c.is_ascii_lowercase()) else {
        return false;
    };
    let (patch, tail) = rest.split_at(letter);
    let release: String = tail
        .chars()
        .skip(1)
        .take_while(char::is_ascii_digit)
        .collect();
    text.len() <= 32 && digits(major) && digits(minor) && digits(patch) && digits(&release)
}

fn unreal_package(_: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    const MAGIC: u32 = 0x9E2A_83C1;
    let word = if field::u32le(head, 0) == Some(MAGIC) {
        field::u32le
    } else if field::u32be(head, 0) == Some(MAGIC) {
        field::u32be
    } else {
        return None;
    };
    let get = |at| word(head, at);
    let format = if ext == "umap" {
        "Unreal map"
    } else {
        "Unreal package"
    };
    let mut info = game(format, "application/x-unreal-package");
    let legacy = get(4).unwrap_or(0);
    match legacy as i32 {
        layout @ -9..=-2 => {
            // The third-generation version follows, except in layout -4.
            let at = if layout == -4 { 8 } else { 12 };
            let four = get(at);
            let five = if layout <= -8 { get(at + 4) } else { None };
            let generation = match (four, five) {
                (_, Some(5..)) => "Unreal Engine 5",
                (Some(1..), _) => "Unreal Engine 4",
                // Cooked packages store zeros for both.
                _ => "",
            };
            info.fact("Engine", generation);
            number(&mut info, "UE5 object version", five.filter(|&v| v > 0));
            number(&mut info, "UE4 object version", four.filter(|&v| v > 0));
            if four == Some(0) && five.unwrap_or(0) == 0 {
                info.fact("Object version", "Not recorded");
            }
        }
        0.. => {
            let (version, licensee) = (legacy & 0xFFFF, legacy >> 16);
            if version > 0 {
                info.fact("Package version", version.to_string());
                info.fact("Licensee version", licensee.to_string());
            }
        }
        _ => {}
    }
    Some(info)
}

/// The magic is in a footer whose length changed between versions.
fn unreal_pak(src: &mut Source) -> Option<AssetInspection> {
    const TAIL: u64 = 205;
    let len = src.len();
    let start = len.saturating_sub(TAIL);
    let tail = src.read_up_to(start, TAIL as usize);
    // Distance of the magic from the end, and the versions stored that way.
    let layouts = [(44, 1..=7), (172, 8..=8), (204, 8..=20), (205, 9..=9)];
    let (at, version) = layouts.iter().find_map(|(back, versions)| {
        let at = tail.len().checked_sub(*back)?;
        let version = field::u32le(&tail, at + 4)?;
        (field::u32le(&tail, at)? == 0x5A6F_12E1 && versions.contains(&version))
            .then_some((at, version))
    })?;
    let (index, size) = (field::u64le(&tail, at + 8)?, field::u64le(&tail, at + 16)?);
    if index.checked_add(size)? > start + at as u64 {
        return None;
    }
    let mut info = game("Unreal pak archive", "application/x-unreal-pak");
    info.fact("Pak version", version.to_string());
    // Version 4 added the flag in the byte before the magic.
    let encrypted = version >= 4 && at.checked_sub(1).and_then(|at| tail.get(at)) == Some(&1);
    if encrypted {
        info.fact("Index", "Encrypted");
        return Some(info);
    }
    let raw = src.read_up_to(index, 4096);
    let mut data = Cursor::new(&raw, 0);
    // A length-prefixed mount point, then the number of files.
    if let Some(mount) = data
        .u32le()
        .and_then(|n| data.take(usize::try_from(n).ok()?))
    {
        let mount = ascii(mount);
        if !mount.is_empty() {
            number(&mut info, "Files", data.u32le());
            info.fact("Mount point", mount);
        }
    }
    Some(info)
}

// ---- Levels and packages ----

/// Facts from the entity text every BSP carries: how many, and the map title.
fn entities(info: &mut AssetInspection, src: &mut Source, at: u32, len: u32) -> bool {
    let Some(raw) = usize::try_from(len)
        .ok()
        .and_then(|len| src.read_at(at.into(), len))
    else {
        return false;
    };
    let whole = String::from_utf8_lossy(&raw);
    if !whole.trim_start().starts_with('{') {
        return false;
    }
    let world = whole.split('}').next().unwrap_or_default();
    let title = world.lines().find_map(|line| {
        let line = line.trim().strip_prefix("\"message\"")?;
        Some(line.trim().trim_matches('"').to_string())
    });
    info.fact("Title", title.unwrap_or_default());
    let count = whole
        .lines()
        .filter(|line| line.trim_start().starts_with('{'))
        .count();
    info.fact("Entities", count.to_string());
    true
}

fn id_bsp(src: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    const MIME: &str = "application/x-bsp";
    let get = |at| field::u32le(head, at);
    let version = get(4)?;
    let (name, at) = match head.get(..4)? {
        b"IBSP" => match version {
            38 => ("Quake II level", 8),
            46 => ("Quake III level", 8),
            47 => ("Return to Castle Wolfenstein level", 8),
            _ => ("Quake engine level", 8),
        },
        b"RBSP" | b"FBSP" if version == 1 => ("Quake III engine level", 8),
        b"BSP2" => ("Quake level (BSP2)", 4),
        b"2PSB" => ("Quake level (2PSB)", 4),
        // A bare version number: believed only when every section of the file
        // it describes is there.
        &[number @ (29 | 30), 0, 0, 0] if ext == "bsp" => {
            for lump in 0..15 {
                let end = u64::from(get(4 + lump * 8)?) + u64::from(get(8 + lump * 8)?);
                if end > src.len() {
                    return None;
                }
            }
            let name = if number == 29 {
                "Quake level"
            } else {
                "Half-Life level"
            };
            let mut info = game(name, MIME);
            if !entities(&mut info, src, get(4)?, get(8)?) {
                return None;
            }
            info.fact("BSP version", number.to_string());
            return Some(info);
        }
        _ => return None,
    };
    let mut info = game(name, MIME);
    if let (Some(offset), Some(len)) = (get(at), get(at + 4)) {
        entities(&mut info, src, offset, len);
    }
    if at == 8 {
        info.fact("BSP version", version.to_string());
    }
    Some(info)
}

fn valve_bsp(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let get = |at| field::u32le(head, at);
    if !head.starts_with(b"VBSP") {
        return None;
    }
    let mut info = game("Source engine level", "application/x-bsp");
    if let (Some(offset), Some(len)) = (get(8), get(12)) {
        entities(&mut info, src, offset, len);
    }
    // Some licensees keep their own version in the high half.
    number(&mut info, "BSP version", get(4).map(|v| v & 0xFFFF));
    // After the 64 sections of 16 bytes.
    number(&mut info, "Map revision", get(1032));
    Some(info)
}

/// Fixed-size directory records, read in one piece.
fn records(src: &mut Source, at: u32, count: u32, size: usize) -> Vec<u8> {
    let room = MAX_DIRECTORY / size;
    let count = usize::try_from(count).unwrap_or(room).min(room);
    src.read_up_to(at.into(), count * size)
}

/// Git's own packfiles start with `PACK` as well; their next fields do not
/// describe a directory inside the file.
fn quake_pak(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let (at, len) = (field::u32le(head, 4)?, field::u32le(head, 8)?);
    if !head.starts_with(b"PACK")
        || at < 12
        || len % 64 != 0
        || u64::from(at) + u64::from(len) > src.len()
    {
        return None;
    }
    let count = len / 64;
    let mut list = Lister::default();
    for record in records(src, at, count, 64).as_chunks::<64>().0 {
        let size = field::u32le(record, 60).map(u64::from);
        list.add(&text(record.get(..56)?), size);
    }
    let mut info = game("Quake PAK archive", "application/x-quake-pak");
    info.fact("Files", count.to_string());
    info.listing = Some(list.finish(Some(count.into())));
    Some(info)
}

fn doom_wad(src: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    let (count, at) = (field::u32le(head, 4)?, field::u32le(head, 8)?);
    let (format, kind, size, name) = match head.get(..4)? {
        b"IWAD" => ("Doom WAD", "Complete game", 16usize, 8..16),
        b"PWAD" => ("Doom WAD", "Add-on", 16, 8..16),
        b"WAD2" => ("Quake texture WAD", "", 32, 16..32),
        b"WAD3" => ("Half-Life texture WAD", "", 32, 16..32),
        _ => return None,
    };
    let sound = at >= 12 && u64::from(at) + u64::from(count) * size as u64 <= src.len();
    if !sound && ext != "wad" {
        return None;
    }
    let mut info = game(format, "application/x-doom-wad");
    info.fact("Contents", kind);
    if sound {
        info.fact("Lumps", count.to_string());
        let mut list = Lister::default();
        for record in records(src, at, count, size).chunks_exact(size) {
            // The size in the file follows the offset in both layouts.
            let bytes = field::u32le(record, 4).map(u64::from);
            list.add(&text(record.get(name.clone())?), bytes);
        }
        info.listing = Some(list.finish(Some(count.into())));
    }
    Some(info)
}

fn valve_vpk(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(&[0x34, 0x12, 0xAA, 0x55]) {
        return None;
    }
    let mut info = game("Valve package", "application/x-valve-pak");
    let version = field::u32le(head, 4);
    let start = match version {
        Some(1) => 12,
        Some(2) => 28,
        _ => {
            number(&mut info, "Version", version);
            return Some(info);
        }
    };
    let size = field::u32le(head, 8).map_or(0, |n| n as usize);
    let raw = src.read_up_to(start, size.min(MAX_DIRECTORY));
    let mut list = Lister::default();
    let whole = vpk_tree(&raw, &mut list).is_some();
    // The header has no count, so one is only known from the whole tree.
    if whole {
        info.fact("Files", list.seen.to_string());
    }
    if list.seen > 0 {
        let total = whole.then_some(list.seen);
        info.listing = Some(list.finish(total));
    }
    number(&mut info, "Version", version);
    Some(info)
}

/// Extension, folder and name are nested NUL-terminated lists, each closed by
/// an empty string; a single space stands for "none".
fn vpk_tree(raw: &[u8], list: &mut Lister) -> Option<()> {
    let mut data = Cursor::new(raw, 0);
    loop {
        let kind = data.until_nul()?;
        if kind.is_empty() {
            return Some(());
        }
        let kind = text(kind);
        loop {
            let folder = data.until_nul()?;
            if folder.is_empty() {
                break;
            }
            let folder = text(folder);
            loop {
                let name = data.until_nul()?;
                if name.is_empty() {
                    break;
                }
                let entry = data.take(18)?;
                let preload = field::u16le(entry, 4)?;
                let length = field::u32le(entry, 12)?;
                data.take(preload.into())?;
                let mut path = text(name);
                if !folder.is_empty() {
                    path = format!("{folder}/{path}");
                }
                if !kind.is_empty() {
                    path = format!("{path}.{kind}");
                }
                list.add(&path, Some(u64::from(preload) + u64::from(length)));
            }
        }
    }
}

fn bethesda_bsa(src: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    const MIME: &str = "application/x-bethesda-bsa";
    let get = |at| field::u32le(head, at);
    if head.starts_with(b"BSA\0") {
        let version = get(4)?;
        let mut info = game("Bethesda archive", MIME);
        info.fact(
            "Made for",
            match version {
                103 => "Oblivion",
                104 => "Fallout 3, New Vegas or Skyrim",
                105 => "Skyrim Special Edition",
                _ => "",
            },
        );
        number(&mut info, "Files", get(20));
        number(&mut info, "Folders", get(16));
        if get(12).is_some_and(|flags| flags & 4 != 0) {
            info.fact("Compression", "On by default");
        }
        info.fact("Version", version.to_string());
        return Some(info);
    }
    // Morrowind: a version number, a hash table offset and a file count, with
    // eight bytes of hash per file after the 12-byte header and the tables.
    let (hashes, files) = (get(4)?, get(8)?);
    let end = 12 + u64::from(hashes) + 8 * u64::from(files);
    if ext != "bsa"
        || get(0)? != 0x100
        || files == 0
        || end > src.len()
        || u64::from(hashes) < 12 * u64::from(files)
    {
        return None;
    }
    let mut info = game("Bethesda archive", MIME);
    info.fact("Made for", "Morrowind");
    info.fact("Files", files.to_string());
    Some(info)
}

fn bethesda_ba2(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(b"BTDX") {
        return None;
    }
    let mut info = game("Bethesda archive (BA2)", "application/x-bethesda-ba2");
    let files = field::u32le(head, 12);
    number(&mut info, "Files", files);
    info.fact(
        "Contents",
        match head.get(8..12) {
            Some(b"GNRL") => "General files",
            Some(b"DX10") => "Textures",
            _ => "",
        },
    );
    number(&mut info, "Version", field::u32le(head, 4));
    // Names are in a table of their own, in the order of the file records.
    if let (Some(files), Some(names @ 24..)) = (files, field::u64le(head, 16)) {
        let raw = src.read_up_to(names, MAX_DIRECTORY);
        let mut data = Cursor::new(&raw, 0);
        let mut list = Lister::default();
        for _ in 0..files {
            let Some(name) = data.u16le().and_then(|len| data.take(len.into())) else {
                break;
            };
            list.add(&text(name), None);
        }
        if list.seen > 0 {
            info.listing = Some(list.finish(Some(files.into())));
        }
    }
    Some(info)
}

fn mpq(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    const MIME: &str = "application/x-mpq";
    let (format, at) = if head.starts_with(b"MPQ\x1A") {
        ("Blizzard MPQ archive", 0)
    } else if head.starts_with(b"MPQ\x1B") {
        // User data first, as in StarCraft II replays and maps.
        (
            "Blizzard MPQ archive",
            u64::from(field::u32le(head, 8).unwrap_or(0)),
        )
    } else if head.starts_with(b"HM3W") {
        ("Warcraft III map", 512)
    } else {
        return None;
    };
    let mut info = game(format, MIME);
    if at == 512 && head.starts_with(b"HM3W") {
        let name = Cursor::new(head, 8).until_nul();
        info.fact("Title", text(name.unwrap_or_default()));
    }
    let header = src.read_up_to(at, 32);
    if header.starts_with(b"MPQ\x1A") {
        // A block is a stored file, a deleted one or an internal list.
        number(&mut info, "Blocks", field::u32le(&header, 28));
        let shift = field::u16le(&header, 14).filter(|&shift| shift <= 20);
        info.fact(
            "Sector size",
            shift.map_or(String::new(), |shift| size_text(512u64 << shift)),
        );
        number(
            &mut info,
            "Format version",
            field::u16le(&header, 12).map(|v| u32::from(v) + 1),
        );
    }
    Some(info)
}

fn renpy(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let version = head.strip_prefix(b"RPA-")?.get(..4)?;
    let &[major @ b'1'..=b'9', b'.', minor @ b'0'..=b'9', b' '] = version else {
        return None;
    };
    let mut info = game("Ren'Py archive", "application/x-renpy-rpa");
    info.fact(
        "Archive version",
        format!("{}.{}", major as char, minor as char),
    );
    Some(info)
}

/// `FORM` is also IFF, which is big-endian and never has a `GEN8` chunk.
fn gamemaker(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(b"FORM") || head.get(8..12)? != b"GEN8" {
        return None;
    }
    let get = |at| field::u32le(head, at);
    let mut info = game("GameMaker data", "application/x-gamemaker-data");
    // Names are offsets of the text, with its length in the word before it.
    let mut name = |at| {
        let at = u64::from(get(at)?).checked_sub(4)?;
        let len = field::u32le(&src.read_at(at, 4)?, 0)?;
        let raw = src.read_at(at + 4, usize::try_from(len).ok().filter(|&n| n <= 1024)?)?;
        Some(text(&raw))
    };
    let display = name(116).unwrap_or_default();
    let project = name(56).unwrap_or_default();
    info.fact("Game", if display.is_empty() { project } else { display });
    if let (Some(a @ 1..), Some(b), Some(c), Some(d)) = (get(60), get(64), get(68), get(72)) {
        info.fact("GameMaker version", format!("{a}.{b}.{c}.{d}"));
    }
    if let (Some(w @ 1..=65_536), Some(h @ 1..=65_536)) = (get(76), get(80)) {
        info.fact("Window size", format!("{w} × {h}"));
    }
    number(&mut info, "Bytecode version", head.get(17));
    Some(info)
}

fn rpg_maker(_: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    const MIME: &str = "application/x-rpg-maker";
    if head.starts_with(b"RGSSAD\0") {
        let version = *head.get(7)?;
        let mut info = game("RPG Maker archive", MIME);
        info.fact(
            "Made with",
            match (version, ext) {
                (3, _) => "RPG Maker VX Ace",
                (1, "rgss2a") => "RPG Maker VX",
                (1, "rgssad") => "RPG Maker XP",
                (1, _) => "RPG Maker XP or VX",
                _ => "",
            },
        );
        info.fact("Contents", "Encrypted");
        info.fact("Version", version.to_string());
        return Some(info);
    }
    if head.starts_with(b"RPGMV\0\0\0") {
        // The header hides what was encrypted; only the extension says.
        let kind = match ext {
            "rpgmvp" | "png_" => "image",
            "rpgmvm" | "m4a_" | "rpgmvo" | "ogg_" => "audio",
            _ => "asset",
        };
        let mut info = game(format!("RPG Maker MV/MZ {kind}"), MIME);
        info.fact("Contents", "Encrypted");
        return Some(info);
    }
    None
}

fn aseprite(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let short = |at| field::u16le(head, at);
    let depth = short(12)?;
    // Two bytes of magic in the file header and two more in the first frame.
    if short(4)? != 0xA5E0 || short(132)? != 0xF1FA || !matches!(depth, 8 | 16 | 32) {
        return None;
    }
    let (frames, width, height) = (short(6)?, short(8)?, short(10)?);
    let mut info = game("Aseprite sprite", "image/x-aseprite");
    info.fact("Dimensions", format!("{width} × {height}"));
    info.fact("Frames", frames.to_string());
    let (layers, millis) = aseprite_frames(src, frames);
    number(&mut info, "Layers", layers);
    if let (Some(millis), 2..) = (millis, frames) {
        info.fact("Duration", duration_text(millis as f64 / 1000.0));
    }
    info.fact(
        "Colour depth",
        match depth {
            8 => "Indexed, 8 bits per pixel",
            16 => "Greyscale, 16 bits per pixel",
            _ => "RGBA, 32 bits per pixel",
        },
    );
    if depth == 8 {
        // Zero stands for 256, from before the field existed.
        number(
            &mut info,
            "Palette colours",
            short(32).map(|n| if n == 0 { 256 } else { n }),
        );
    }
    Some(info)
}

/// Layers, all of which the first frame declares, and the playing time. Either
/// is `None` when the file could not be walked to where it is settled.
fn aseprite_frames(src: &mut Source, frames: u16) -> (Option<u32>, Option<u64>) {
    let mut at = 128u64;
    let mut millis = 0u64;
    let mut layers = None;
    for frame in 0..frames {
        let Some(raw) = src.read_at(at, 16) else {
            return (layers, None);
        };
        let (Some(size), Some(0xF1FA), Some(old), Some(time), Some(new)) = (
            field::u32le(&raw, 0),
            field::u16le(&raw, 4),
            field::u16le(&raw, 6),
            field::u16le(&raw, 8),
            field::u32le(&raw, 12),
        ) else {
            return (layers, None);
        };
        if size < 16 {
            return (layers, None);
        }
        millis += u64::from(time);
        if frame == 0 {
            let chunks = if new == 0 { u32::from(old) } else { new };
            layers = aseprite_layers(src, at + 16, at + u64::from(size), chunks);
        }
        at += u64::from(size);
    }
    (layers, Some(millis))
}

fn aseprite_layers(src: &mut Source, mut at: u64, end: u64, chunks: u32) -> Option<u32> {
    // Half the reads an inspection may make, so the frames can still be walked.
    if chunks > 10_000 {
        return None;
    }
    let mut layers = 0;
    for _ in 0..chunks {
        let raw = src.read_at(at, 6)?;
        let (size, kind) = (field::u32le(&raw, 0)?, field::u16le(&raw, 4)?);
        let next = at + u64::from(size);
        if size < 6 || next > end {
            return None;
        }
        layers += u32::from(kind == 0x2004);
        at = next;
    }
    Some(layers)
}

// ---- Console ROMs ----

fn nes(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if !head.starts_with(b"NES\x1A") {
        return None;
    }
    let &[prg, chr, flags6, flags7, b8, b9, _, _, b12, b13, b14, b15] = head.get(4..16)? else {
        return None;
    };
    let second = flags7 & 0x0C == 0x08;
    let format = if second {
        "NES ROM (NES 2.0)"
    } else {
        "NES ROM (iNES)"
    };
    let mut info = game(format, "application/x-nes-rom");
    let mut mapper = u16::from(flags6 >> 4);
    // Old tools wrote their name over the end of the header, and the byte with
    // the high half of the mapper with it.
    if second || [b12, b13, b14, b15] == [0; 4] {
        mapper |= u16::from(flags7 & 0xF0);
    }
    let high = if second { b9 } else { 0 };
    // A high half of 15 marks an exponent form that no licensed game uses.
    let banks = |low: u8, high: u8, unit: u64| {
        (high != 15).then(|| (u64::from(high) << 8 | u64::from(low)) * unit)
    };
    if second {
        mapper |= u16::from(b8 & 15) << 8;
    }
    info.fact("Mapper", mapper.to_string());
    if second && b8 >> 4 != 0 {
        info.fact("Submapper", (b8 >> 4).to_string());
    }
    if let Some(size) = banks(prg, high & 15, 16 * 1024) {
        info.fact("Program ROM", size_text(size));
    }
    match banks(chr, high >> 4, 8 * 1024) {
        Some(0) => info.fact("Graphics ROM", "None (uses RAM)"),
        Some(size) => info.fact("Graphics ROM", size_text(size)),
        None => {}
    }
    info.fact(
        "Mirroring",
        match flags6 & 9 {
            0 => "Horizontal",
            1 => "Vertical",
            _ => "Four-screen",
        },
    );
    if flags6 & 2 != 0 {
        info.fact("Battery save", "Yes");
    }
    if second {
        info.fact(
            "Region",
            match b12 & 3 {
                0 => "NTSC",
                1 => "PAL",
                2 => "NTSC and PAL",
                _ => "Dendy",
            },
        );
    }
    Some(info)
}

/// The bitmap every cartridge must hold for the console to start it.
#[rustfmt::skip]
const GAME_BOY_LOGO: [u8; 48] = [
    0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0C, 0x00, 0x0D,
    0x00, 0x08, 0x11, 0x1F, 0x88, 0x89, 0x00, 0x0E, 0xDC, 0xCC, 0x6E, 0xE6, 0xDD, 0xDD, 0xD9, 0x99,
    0xBB, 0xBB, 0x67, 0x63, 0x6E, 0x0E, 0xEC, 0xCC, 0xDD, 0xDC, 0x99, 0x9F, 0xBB, 0xB9, 0x33, 0x3E,
];

fn game_boy(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    if head.get(0x104..0x134)? != GAME_BOY_LOGO {
        return None;
    }
    let sum = head
        .get(0x134..0x14D)?
        .iter()
        .fold(0u8, |sum, &b| sum.wrapping_sub(b).wrapping_sub(1));
    if head.get(0x14D) != Some(&sum) {
        return None;
    }
    let byte = |at| head.get(at).copied().unwrap_or(0);
    let colour = byte(0x143);
    let (format, mime) = if colour & 0x80 != 0 {
        ("Game Boy Color ROM", "application/x-gameboy-color-rom")
    } else {
        ("Game Boy ROM", "application/x-gameboy-rom")
    };
    let mut info = game(format, mime);
    // The colour flag took over the last byte of the title.
    let end = if colour & 0x80 != 0 { 0x143 } else { 0x144 };
    info.fact("Title", ascii(head.get(0x134..end).unwrap_or_default()));
    info.fact(
        "Runs on",
        match colour {
            0xC0 => "Game Boy Color only",
            0x80 => "Game Boy and Game Boy Color",
            _ => "",
        },
    );
    info.fact(
        "Cartridge",
        match byte(0x147) {
            0x00 | 0x08 | 0x09 => "ROM only",
            0x01..=0x03 => "MBC1",
            0x05 | 0x06 => "MBC2",
            0x0B..=0x0D => "MMM01",
            0x0F..=0x13 => "MBC3",
            0x19..=0x1E => "MBC5",
            0x20 => "MBC6",
            0x22 => "MBC7",
            0xFC => "Pocket Camera",
            0xFE => "HuC3",
            0xFF => "HuC1",
            _ => "",
        },
    );
    if let shift @ 0..=8 = byte(0x148) {
        info.fact("ROM size", size_text((32 * 1024) << shift));
    }
    info.fact(
        "Save RAM",
        match byte(0x149) {
            2 => "8 KB",
            3 => "32 KB",
            4 => "128 KB",
            5 => "64 KB",
            _ => "",
        },
    );
    if byte(0x146) == 3 {
        info.fact("Super Game Boy", "Supported");
    }
    Some(info)
}

fn game_boy_advance(_: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let header = head.get(0xA0..0xBE)?;
    let (covered, stored) = header.split_at(29);
    let sum = covered
        .iter()
        .fold(0u8, |sum, &b| sum.wrapping_sub(b))
        .wrapping_sub(0x19);
    // A fixed byte, the checksum, and the ARM branch every image starts with.
    if head.get(0xB2) != Some(&0x96) || stored.first() != Some(&sum) || head.get(3) != Some(&0xEA) {
        return None;
    }
    let mut info = game("Game Boy Advance ROM", "application/x-gba-rom");
    info.fact("Title", ascii(header.get(..12).unwrap_or_default()));
    info.fact("Game code", ascii(header.get(12..16).unwrap_or_default()));
    info.fact("Maker code", ascii(header.get(16..18).unwrap_or_default()));
    number(&mut info, "Revision", header.get(28));
    Some(info)
}

/// The CRC the DS firmware uses (reflected 0x8005, starting at all ones).
fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xFFFF, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte), |crc, _| {
            if crc & 1 == 1 {
                crc >> 1 ^ 0xA001
            } else {
                crc >> 1
            }
        })
    })
}

fn nintendo_ds(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    let header = head.get(..0x15E)?;
    // Two bytes match by chance once in 65536 files, so the logo's checksum
    // inside the header's, and where the program starts, must be right as well.
    // Homebrew may carry a logo of its own, but its tools checksum that too.
    let program = field::u32le(head, 0x20)?;
    if field::u16le(head, 0x15E)? != crc16(header)
        || field::u16le(head, 0x15C)? != crc16(head.get(0xC0..0x15C)?)
        || program < 0x200
        || u64::from(program) >= src.len()
    {
        return None;
    }
    let unit = *head.get(0x12)?;
    let (format, mime) = match unit {
        0 | 2 => ("Nintendo DS ROM", "application/x-nintendo-ds-rom"),
        3 => ("Nintendo DSi ROM", "application/x-nintendo-ds-rom"),
        _ => return None,
    };
    let mut info = game(format, mime);
    info.fact("Title", ascii(header.get(..12).unwrap_or_default()));
    info.fact("Game code", ascii(header.get(12..16).unwrap_or_default()));
    info.fact("Maker code", ascii(header.get(16..18).unwrap_or_default()));
    if let Some(shift @ 0..=15) = header.get(0x14) {
        info.fact("Cartridge size", size_text((128 * 1024) << shift));
    }
    if unit == 2 {
        info.fact("DSi features", "Yes");
    }
    number(&mut info, "Revision", header.get(0x1E));
    Some(info)
}

fn nintendo_64(src: &mut Source, head: &[u8], _: &str) -> Option<AssetInspection> {
    // The same first word in three byte orders: big-endian, byte-swapped by one
    // copier and word-swapped by another.
    let (order, step) = match head.get(..4)? {
        [0x80, 0x37, 0x12, 0x40] => ("Big-endian (z64)", 1),
        [0x37, 0x80, 0x40, 0x12] => ("Byte-swapped (v64)", 2),
        [0x40, 0x12, 0x37, 0x80] => ("Little-endian (n64)", 4),
        _ => return None,
    };
    // The header and the boot code that has to follow it.
    if src.len() < 0x1000 {
        return None;
    }
    let mut header = head.get(..64)?.to_vec();
    for word in header.chunks_exact_mut(step) {
        word.reverse();
    }
    let mut info = game("Nintendo 64 ROM", "application/x-n64-rom");
    info.fact("Title", ascii(header.get(0x20..0x34).unwrap_or_default()));
    let code = header.get(0x3B..0x3F).unwrap_or_default();
    info.fact("Game code", ascii(code));
    info.fact(
        "Region",
        match code.last() {
            Some(b'E') => "North America",
            Some(b'J') => "Japan",
            Some(b'P') => "Europe",
            Some(b'D') => "Germany",
            Some(b'F') => "France",
            Some(b'U') => "Australia",
            _ => "",
        },
    );
    number(&mut info, "Revision", header.get(0x3F));
    info.fact("Byte order", order);
    Some(info)
}

fn mega_drive(_: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    let system = head.get(0x100..0x110)?;
    let name = ascii(system);
    let known = ["SEGA MEGA DRIVE", "SEGA GENESIS", "SEGA 32X", "SEGA PICO"];
    // Unlicensed games write other words after the four the console checks for.
    if !known.iter().any(|known| name.starts_with(known))
        && !(name.starts_with("SEGA") && matches!(ext, "md" | "gen" | "smd" | "32x"))
    {
        return None;
    }
    // A Mega CD disc opens with a mark of its own, then the same header.
    let disc = head.starts_with(b"SEGADISC")
        || head.starts_with(b"SEGABOOTDISC")
        || head.starts_with(b"SEGADATADISC");
    let (format, mime) = match name.as_str() {
        _ if disc => ("Sega CD disc image", "application/x-sega-cd-rom"),
        "SEGA 32X" => ("Sega 32X ROM", "application/x-genesis-rom"),
        "SEGA PICO" => ("Sega Pico ROM", "application/x-genesis-rom"),
        _ => ("Mega Drive ROM", "application/x-genesis-rom"),
    };
    let mut info = game(format, mime);
    let field = |from: usize, to: usize| ascii(head.get(from..to).unwrap_or_default());
    let (domestic, overseas) = (field(0x120, 0x150), field(0x150, 0x180));
    let same = domestic == overseas;
    let (title, other) = if overseas.is_empty() {
        (domestic, String::new())
    } else {
        (overseas, if same { String::new() } else { domestic })
    };
    info.fact("Title", title);
    info.fact("Japanese title", other);
    info.fact("Serial number", field(0x180, 0x18E));
    info.fact("Copyright", field(0x110, 0x120));
    let regions: Vec<&str> = field(0x1F0, 0x1F3)
        .chars()
        .filter_map(|letter| match letter {
            'J' => Some("Japan"),
            'U' => Some("Americas"),
            'E' => Some("Europe"),
            _ => None,
        })
        .collect();
    info.fact("Regions", regions.join(", "));
    info.fact("System", name);
    Some(info)
}

/// SNES images have no signature, only a checksum stored with its complement.
/// That is 16 bits, so the extension and the rest of the header must agree too.
fn snes(src: &mut Source, ext: &str) -> Option<AssetInspection> {
    if !matches!(ext, "sfc" | "smc" | "swc" | "fig") {
        return None;
    }
    // Copiers put 512 bytes of their own in front.
    let copier = if src.len() % 1024 == 512 { 512 } else { 0 };
    let places = [(0x7FC0, "LoROM"), (0xFFC0, "HiROM"), (0x40_FFC0, "ExHiROM")];
    for (at, layout) in places {
        let Some(header) = src.read_at(copier + at, 32) else {
            continue;
        };
        let (Some(complement), Some(checksum)) =
            (field::u16le(&header, 28), field::u16le(&header, 30))
        else {
            continue;
        };
        let &[mode, _, rom, ram, region] = header.get(0x15..0x1A)? else {
            continue;
        };
        // The low nibble of the mode names the layout this place belongs to.
        let agrees = matches!(
            (mode & 0xEF, layout),
            (0x20 | 0x22 | 0x23, "LoROM") | (0x21 | 0x2A, "HiROM") | (0x25, "ExHiROM")
        );
        if checksum ^ complement != 0xFFFF || !agrees || !(5..=13).contains(&rom) || ram > 9 {
            continue;
        }
        let mut info = game("Super Nintendo ROM", "application/vnd.nintendo.snes.rom");
        info.fact("Title", ascii(header.get(..21).unwrap_or_default()));
        info.fact("Memory layout", layout);
        // The header rounds up to a power of two.
        info.fact("Stated ROM size", size_text(1024 << rom));
        if ram > 0 {
            info.fact("Save RAM", size_text(1024 << ram));
        }
        info.fact(
            "Region",
            match region {
                0 => "Japan",
                1 => "North America",
                2 => "Europe",
                _ => "",
            },
        );
        info.fact("Copier header", if copier > 0 { "Yes" } else { "" });
        return Some(info);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(bytes: &[u8], ext: &str) -> Option<AssetInspection> {
        let mut file = std::io::Cursor::new(bytes);
        inspect(&mut Source::new(&mut file).unwrap(), ext)
    }

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    /// `length` zero bytes, a signature, and little-endian words.
    fn words(length: usize, magic: &[u8], fields: &[(usize, u32)]) -> Vec<u8> {
        let mut out = vec![0; length];
        put(&mut out, 0, magic);
        for &(at, value) in fields {
            put(&mut out, at, &value.to_le_bytes());
        }
        out
    }

    struct Fixture {
        bytes: Vec<u8>,
        ext: &'static str,
        kind: AssetKind,
        format: &'static str,
        facts: &'static [(&'static str, &'static str)],
        listing: &'static [(&'static str, Option<u64>)],
    }

    fn fixture(
        kind: AssetKind,
        ext: &'static str,
        bytes: Vec<u8>,
        format: &'static str,
        facts: &'static [(&'static str, &'static str)],
    ) -> Fixture {
        Fixture {
            bytes,
            ext,
            kind,
            format,
            facts,
            listing: &[],
        }
    }

    fn glb_file(json: &str) -> Vec<u8> {
        let mut out = words(20, b"glTF", &[(4, 2), (12, json.len() as u32)]);
        put(&mut out, 16, b"JSON");
        out.extend_from_slice(json.as_bytes());
        out
    }

    fn models() -> Vec<Fixture> {
        use AssetKind::Model;
        let glb = glb_file(
            r#"{"asset":{"generator":"Ed \"it\" 1, {[","version":"2.0","extras":{"version":"9"}},
            "nodes":[{"name":"a,b]","children":[1,2]},{},{}],"meshes":[{"primitives":[{},{}]}],
            "materials":[],"extras":{"textures":[1,2]},"animations":[{"nodes":[1]},[2,3]]}  "#,
        );
        let mut stl = words(84 + 100, b"exporter 1.0", &[(80, 2)]);
        for (at, value) in [
            (84 + 12, -1.5f32),
            (84 + 50 + 16, 2.0),
            (84 + 50 + 44, 0.25),
        ] {
            put(&mut stl, at, &value.to_le_bytes());
        }
        let mut fbx = b"Kaydara FBX Binary  \0\x1A\0".to_vec();
        fbx.extend_from_slice(&7400u32.to_le_bytes());
        fbx.extend_from_slice(&[0; 16]);
        let mut ply = b"ply\nformat binary_little_endian 1.0\ncomment by hand\n\
            element vertex 8\nproperty float x\nelement face 12\nend_header\n"
            .to_vec();
        ply.extend_from_slice(&[0; 32]);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gzip, b"BLENDER-v279RENDER plus the rest").unwrap();
        let md2 = words(
            68,
            b"IDP2",
            &[
                (4, 8),
                (8, 256),
                (12, 128),
                (20, 2),
                (24, 99),
                (32, 180),
                (40, 198),
            ],
        );
        let mut md3 = words(108, b"IDP3", &[(4, 15), (76, 5), (80, 1), (84, 3)]);
        put(&mut md3, 8, b"models/a.md3");
        let mdl = words(
            84,
            b"IDPO",
            &[
                (4, 6),
                (48, 1),
                (52, 64),
                (56, 32),
                (60, 70),
                (64, 130),
                (68, 6),
            ],
        );
        let mut source = words(256, b"IDST", &[(4, 48), (156, 40), (188, 7), (204, 2)]);
        put(&mut source, 12, b"props/crate.mdl");
        let mut gold = words(256, b"IDST", &[(4, 10), (140, 30), (164, 5), (180, 3)]);
        put(&mut gold, 8, b"barney.mdl");
        // Main chunk, version chunk, editor chunk with one object, one material.
        let mut max = words(6 + 10 + 6 + 9 + 6, b"\x4D\x4D", &[(2, 37)]);
        put(&mut max, 6, &[2, 0, 10, 0, 0, 0, 3, 0, 0, 0]);
        put(&mut max, 16, &[0x3D, 0x3D, 21, 0, 0, 0]);
        put(&mut max, 22, &[0x00, 0x40, 9, 0, 0, 0, b'A', b'B', 0]);
        put(&mut max, 31, &[0xFF, 0xAF, 6, 0, 0, 0]);
        vec![
            fixture(
                Model,
                "glb",
                glb,
                "glTF binary model",
                &[
                    ("glTF version", "2.0"),
                    ("Generator", "Ed \"it\" 1, {["),
                    ("Meshes", "1"),
                    ("Animations", "2"),
                    ("Nodes", "3"),
                ],
            ),
            fixture(
                Model,
                "stl",
                stl,
                "STL model",
                &[
                    ("Triangles", "2"),
                    ("Bounds", "1.5 × 2 × 0.25"),
                    ("Header", "exporter 1.0"),
                ],
            ),
            fixture(Model, "", fbx, "FBX model", &[("FBX version", "7.4")]),
            fixture(
                Model,
                "",
                ply,
                "PLY model",
                &[
                    ("Vertices", "8"),
                    ("Faces", "12"),
                    ("Encoding", "Binary, little-endian"),
                    ("Comment", "by hand"),
                ],
            ),
            fixture(
                Model,
                "",
                b"BLENDER-v405REND\0\0\0\0".to_vec(),
                "Blender file",
                &[("Blender version", "4.5")],
            ),
            fixture(
                Model,
                "",
                b"BLENDER17-01v0500REND\0".to_vec(),
                "Blender file",
                &[("Blender version", "5.0")],
            ),
            fixture(
                Model,
                "blend",
                gzip.finish().unwrap(),
                "Blender file",
                &[("Blender version", "2.79"), ("Compression", "Gzip")],
            ),
            fixture(
                Model,
                "md2",
                md2,
                "Quake II model",
                &[
                    ("Triangles", "180"),
                    ("Vertices", "99"),
                    ("Frames", "198"),
                    ("Skins", "2"),
                    ("Skin size", "256 × 128"),
                ],
            ),
            fixture(
                Model,
                "md3",
                md3,
                "Quake III model",
                &[
                    ("Name", "models/a.md3"),
                    ("Surfaces", "3"),
                    ("Frames", "5"),
                    ("Tags", "1"),
                ],
            ),
            fixture(
                Model,
                "mdl",
                mdl,
                "Quake model",
                &[
                    ("Triangles", "130"),
                    ("Vertices", "70"),
                    ("Frames", "6"),
                    ("Skins", "1"),
                    ("Skin size", "64 × 32"),
                ],
            ),
            fixture(
                Model,
                "mdl",
                source,
                "Source model",
                &[
                    ("Name", "props/crate.mdl"),
                    ("Bones", "40"),
                    ("Sequences", "7"),
                    ("Textures", "2"),
                    ("Version", "48"),
                ],
            ),
            fixture(
                Model,
                "mdl",
                gold,
                "GoldSrc model",
                &[
                    ("Name", "barney.mdl"),
                    ("Bones", "30"),
                    ("Sequences", "5"),
                    ("Textures", "3"),
                    ("Version", "10"),
                ],
            ),
            fixture(
                Model,
                "3ds",
                max,
                "3D Studio model",
                &[("Objects", "1"), ("Materials", "1"), ("Version", "3")],
            ),
        ]
    }

    fn godot_file(version: u32) -> Vec<u8> {
        let mut out = words(96, b"GDPC", &[(4, version), (8, 4), (12, 2), (16, 1)]);
        out.truncate(if version == 1 { 84 } else { 96 });
        if version == 3 {
            put(&mut out, 32, &104u64.to_le_bytes());
            out.extend_from_slice(&[0xEE; 8]);
        }
        out.extend_from_slice(&2u32.to_le_bytes());
        for (name, size) in [("res://a.gd\0\0", 10u64), ("res://icon.png\0\0", 99)] {
            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&[0; 8]);
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&vec![0; if version == 1 { 16 } else { 20 }]);
        }
        out
    }

    fn unreal_pak_file(version: u32) -> Vec<u8> {
        let mut out = vec![1; 300];
        let index = out.len() as u64;
        out.extend_from_slice(&9u32.to_le_bytes());
        out.extend_from_slice(b"../../..\0");
        out.extend_from_slice(&7u32.to_le_bytes());
        let size = out.len() as u64 - index;
        out.push(0);
        out.extend_from_slice(&0x5A6F_12E1u32.to_le_bytes());
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&index.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&[0; 20]);
        out.extend_from_slice(&vec![0; if version >= 8 { 160 } else { 0 }]);
        out
    }

    const ENTITIES: &[u8] = b"{\n\"classname\" \"worldspawn\"\n\"message\" \"The Slipgate\"\n}\n{\n\"classname\" \"light\"\n}\n\0";

    fn bsp_file(magic: &[u8], first: usize, length: usize) -> Vec<u8> {
        let size = ENTITIES.len() as u32;
        let mut out = words(length, magic, &[(first, length as u32), (first + 4, size)]);
        out.extend_from_slice(ENTITIES);
        out
    }

    fn packages() -> Vec<Fixture> {
        use AssetKind::Game;
        let mut resource = words(64, b"RSRC", &[(12, 4), (16, 3), (20, 5), (24, 12)]);
        put(&mut resource, 28, b"PackedScene\0");
        let unity = b"UnityFS\0\0\0\0\x085.x.x\x002021.3.16f1\0\0\0\0\0\0\0\x01\0".to_vec();
        let mut serialized = vec![0; 200];
        put(&mut serialized, 8, &22u32.to_be_bytes());
        put(&mut serialized, 20, &80u32.to_be_bytes());
        put(&mut serialized, 24, &200u64.to_be_bytes());
        put(&mut serialized, 32, &144u64.to_be_bytes());
        put(&mut serialized, 48, b"2022.3.10f1\0");
        let magic = 0x9E2A_83C1u32.to_le_bytes();
        let five = words(
            64,
            &magic,
            &[(4, -8i32 as u32), (8, 864), (12, 522), (16, 1009)],
        );
        let four = words(64, &magic, &[(4, -7i32 as u32), (8, 864), (12, 516)]);
        let old = words(64, &magic, &[(4, 25 << 16 | 128)]);

        let mut pak = words(
            12 + 5 + 64,
            b"PACK",
            &[(4, 17), (8, 64), (17 + 56, 12), (17 + 60, 5)],
        );
        put(&mut pak, 17, b"maps/start.bsp");
        let mut wad = words(12 + 32, b"PWAD", &[(4, 2), (8, 12), (12 + 20, 1234)]);
        put(&mut wad, 20, b"MAP01");
        put(&mut wad, 36, b"LINEDEFS");
        let mut wad3 = words(12 + 32, b"WAD3", &[(4, 1), (8, 12), (16, 77), (20, 99)]);
        put(&mut wad3, 28, b"crate1");
        let mut tree = Vec::new();
        for (before, preload, size) in [
            (&b"vmt\0materials/a\0box\0"[..], 0u16, 40u32),
            (b"lid\0", 2, 5),
            (b"\0\0txt\0 \0readme\0", 0, 9),
        ] {
            tree.extend_from_slice(before);
            tree.extend_from_slice(&[0; 4]);
            tree.extend_from_slice(&preload.to_le_bytes());
            tree.extend_from_slice(&[0xFF, 0x7F, 0, 0, 0, 0]);
            tree.extend_from_slice(&size.to_le_bytes());
            tree.extend_from_slice(&[0xFF, 0xFF]);
            tree.extend_from_slice(&vec![7; preload.into()]);
        }
        tree.extend_from_slice(&[0; 3]);
        let mut vpk = words(
            28,
            &[0x34, 0x12, 0xAA, 0x55],
            &[(4, 2), (8, tree.len() as u32)],
        );
        vpk.extend_from_slice(&tree);

        let bsa = words(
            64,
            b"BSA\0",
            &[(4, 105), (8, 36), (12, 7), (16, 3), (20, 20)],
        );
        let morrowind = words(80, &[0, 1, 0, 0], &[(4, 40), (8, 2)]);
        let mut ba2 = words(24 + 36, b"BTDX", &[(4, 1), (12, 1), (16, 60)]);
        put(&mut ba2, 8, b"GNRL");
        ba2.extend_from_slice(b"\x08\0a/b.nif\0"[..10].as_ref());
        let mpq = words(64, b"MPQ\x1A", &[(4, 44), (12, 3 << 16 | 1), (28, 12)]);
        let mut map = words(512, b"HM3W", &[]);
        put(&mut map, 8, b"Lost Temple\0");
        map.extend_from_slice(&mpq);
        let mut maker = words(
            260,
            b"FORM",
            &[
                (4, 252),
                (12, 132),
                (56, 204),
                (116, 224),
                (200, 4),
                (220, 9),
            ],
        );
        put(&mut maker, 8, b"GEN8");
        maker[17] = 17;
        for (at, value) in [(60, 2), (64, 3), (68, 1), (72, 542), (76, 640), (80, 480)] {
            put(&mut maker, at, &u32::to_le_bytes(value));
        }
        put(&mut maker, 204, b"proj");
        put(&mut maker, 224, b"Tiny Game");

        let mut sprite = words(128, &[], &[(28, 0)]);
        put(&mut sprite, 4, &[0xE0, 0xA5, 2, 0, 32, 0, 16, 0, 8, 0]);
        sprite[32] = 16;
        for (time, chunks) in [(100u16, &[0x2004u16, 0x2004, 0x2019][..]), (150, &[])] {
            let size = 16 + chunks.len() as u32 * 8;
            sprite.extend_from_slice(&size.to_le_bytes());
            sprite.extend_from_slice(&[0xFA, 0xF1, chunks.len() as u8, 0]);
            sprite.extend_from_slice(&time.to_le_bytes());
            sprite.extend_from_slice(&[0, 0, chunks.len() as u8, 0, 0, 0]);
            for kind in chunks {
                sprite.extend_from_slice(&[8, 0, 0, 0]);
                sprite.extend_from_slice(&kind.to_le_bytes());
                sprite.extend_from_slice(&[0, 0]);
            }
        }

        let mut out = vec![
            fixture(
                Game,
                "scn",
                resource,
                "Godot resource",
                &[
                    ("Resource type", "PackedScene"),
                    ("Godot version", "4.3"),
                    ("Resource format", "5"),
                ],
            ),
            fixture(
                Game,
                "res",
                words(32, b"RSCC", &[(4, 2), (8, 4096), (12, 99)]),
                "Godot resource",
                &[("Compression", "Zstandard")],
            ),
            fixture(
                Game,
                "",
                unity,
                "Unity asset bundle",
                &[
                    ("Unity version", "2021.3.16f1"),
                    ("Container", "UnityFS"),
                    ("Bundle format", "8"),
                ],
            ),
            fixture(
                Game,
                "assets",
                serialized,
                "Unity serialized file",
                &[
                    ("Unity version", "2022.3.10f1"),
                    ("Serialized format", "22"),
                ],
            ),
            fixture(
                Game,
                "uasset",
                five,
                "Unreal package",
                &[
                    ("Engine", "Unreal Engine 5"),
                    ("UE5 object version", "1009"),
                    ("UE4 object version", "522"),
                ],
            ),
            fixture(
                Game,
                "umap",
                four,
                "Unreal map",
                &[("Engine", "Unreal Engine 4"), ("UE4 object version", "516")],
            ),
            fixture(
                Game,
                "utx",
                old,
                "Unreal package",
                &[("Package version", "128"), ("Licensee version", "25")],
            ),
            fixture(
                Game,
                "bsp",
                bsp_file(&[29, 0, 0, 0], 4, 124),
                "Quake level",
                &[
                    ("Title", "The Slipgate"),
                    ("Entities", "2"),
                    ("BSP version", "29"),
                ],
            ),
            fixture(
                Game,
                "bsp",
                bsp_file(b"IBSP\x2E\0\0\0", 8, 144),
                "Quake III level",
                &[
                    ("Title", "The Slipgate"),
                    ("Entities", "2"),
                    ("BSP version", "46"),
                ],
            ),
            fixture(
                Game,
                "bsp",
                bsp_file(b"VBSP\x14\0\0\0", 8, 1036),
                "Source engine level",
                &[
                    ("Title", "The Slipgate"),
                    ("Entities", "2"),
                    ("BSP version", "20"),
                    ("Map revision", "0"),
                ],
            ),
            Fixture {
                listing: &[("maps/start.bsp", Some(5))],
                ..fixture(Game, "pak", pak, "Quake PAK archive", &[("Files", "1")])
            },
            Fixture {
                listing: &[("MAP01", Some(0)), ("LINEDEFS", Some(1234))],
                ..fixture(
                    Game,
                    "wad",
                    wad,
                    "Doom WAD",
                    &[("Contents", "Add-on"), ("Lumps", "2")],
                )
            },
            Fixture {
                listing: &[("crate1", Some(77))],
                ..fixture(
                    Game,
                    "wad",
                    wad3,
                    "Half-Life texture WAD",
                    &[("Lumps", "1")],
                )
            },
            Fixture {
                listing: &[
                    ("materials/a/box.vmt", Some(40)),
                    ("materials/a/lid.vmt", Some(7)),
                    ("readme.txt", Some(9)),
                ],
                ..fixture(
                    Game,
                    "vpk",
                    vpk,
                    "Valve package",
                    &[("Files", "3"), ("Version", "2")],
                )
            },
            fixture(
                Game,
                "bsa",
                bsa,
                "Bethesda archive",
                &[
                    ("Made for", "Skyrim Special Edition"),
                    ("Files", "20"),
                    ("Folders", "3"),
                    ("Compression", "On by default"),
                    ("Version", "105"),
                ],
            ),
            fixture(
                Game,
                "bsa",
                morrowind,
                "Bethesda archive",
                &[("Made for", "Morrowind"), ("Files", "2")],
            ),
            Fixture {
                listing: &[("a/b.nif", None)],
                ..fixture(
                    Game,
                    "ba2",
                    ba2,
                    "Bethesda archive (BA2)",
                    &[
                        ("Files", "1"),
                        ("Contents", "General files"),
                        ("Version", "1"),
                    ],
                )
            },
            fixture(
                Game,
                "mpq",
                mpq,
                "Blizzard MPQ archive",
                &[
                    ("Blocks", "12"),
                    ("Sector size", "4 KB"),
                    ("Format version", "2"),
                ],
            ),
            fixture(
                Game,
                "w3x",
                map,
                "Warcraft III map",
                &[
                    ("Title", "Lost Temple"),
                    ("Blocks", "12"),
                    ("Sector size", "4 KB"),
                    ("Format version", "2"),
                ],
            ),
            fixture(
                Game,
                "rpa",
                b"RPA-3.0 0000000000000040 42424242\n\0\0".to_vec(),
                "Ren'Py archive",
                &[("Archive version", "3.0")],
            ),
            fixture(
                Game,
                "win",
                maker,
                "GameMaker data",
                &[
                    ("Game", "Tiny Game"),
                    ("GameMaker version", "2.3.1.542"),
                    ("Window size", "640 × 480"),
                    ("Bytecode version", "17"),
                ],
            ),
            fixture(
                Game,
                "rgssad",
                b"RGSSAD\0\x01\x12\x34\x56\x78".to_vec(),
                "RPG Maker archive",
                &[
                    ("Made with", "RPG Maker XP"),
                    ("Contents", "Encrypted"),
                    ("Version", "1"),
                ],
            ),
            fixture(
                Game,
                "rpgmvp",
                b"RPGMV\0\0\0\0\x03\x01\0\0\0\0\0\x99\x88".to_vec(),
                "RPG Maker MV/MZ image",
                &[("Contents", "Encrypted")],
            ),
            fixture(
                Game,
                "ase",
                sprite,
                "Aseprite sprite",
                &[
                    ("Dimensions", "32 × 16"),
                    ("Frames", "2"),
                    ("Layers", "2"),
                    ("Duration", "0.25 s"),
                    ("Colour depth", "Indexed, 8 bits per pixel"),
                    ("Palette colours", "16"),
                ],
            ),
        ];
        const GODOT: [&[(&str, &str)]; 3] = [
            &[
                ("Godot version", "4.2.1"),
                ("Files", "2"),
                ("Package format", "1"),
            ],
            &[
                ("Godot version", "4.2.1"),
                ("Files", "2"),
                ("Package format", "2"),
            ],
            &[
                ("Godot version", "4.2.1"),
                ("Files", "2"),
                ("Package format", "3"),
            ],
        ];
        for (version, facts) in (1..).zip(GODOT) {
            out.push(Fixture {
                listing: &[("res://a.gd", Some(10)), ("res://icon.png", Some(99))],
                ..fixture(Game, "pck", godot_file(version), "Godot package", facts)
            });
        }
        const PAKS: [&[(&str, &str)]; 2] = [
            &[
                ("Pak version", "3"),
                ("Files", "7"),
                ("Mount point", "../../.."),
            ],
            &[
                ("Pak version", "11"),
                ("Files", "7"),
                ("Mount point", "../../.."),
            ],
        ];
        for (version, facts) in [3, 11].into_iter().zip(PAKS) {
            let bytes = unreal_pak_file(version);
            out.push(fixture(Game, "pak", bytes, "Unreal pak archive", facts));
        }
        out
    }

    fn ds_file() -> Vec<u8> {
        let mut ds = vec![0; 0x204];
        put(&mut ds, 0, b"TINYQUEST\0\0\0ATQE01\0\0\x07");
        put(&mut ds, 0x20, &0x200u32.to_le_bytes());
        put(&mut ds, 0xC0, b"a logo");
        ds_checksums(&mut ds);
        ds
    }

    fn ds_checksums(ds: &mut [u8]) {
        let logo = crc16(&ds[0xC0..0x15C]).to_le_bytes();
        put(ds, 0x15C, &logo);
        let header = crc16(&ds[..0x15E]).to_le_bytes();
        put(ds, 0x15E, &header);
    }

    /// The header checksum alone is one chance in 65536, which compiled Python
    /// files were found to meet.
    #[test]
    fn a_ds_header_needs_more_than_its_own_checksum() {
        assert!(look(&ds_file(), "nds").is_some());
        let mut logo = ds_file();
        logo[0x15C] ^= 1;
        let header = crc16(&logo[..0x15E]).to_le_bytes();
        put(&mut logo, 0x15E, &header);
        assert!(look(&logo, "pyc").is_none());
        for program in [0u32, 0x1FF, 0x204, u32::MAX] {
            let mut ds = ds_file();
            put(&mut ds, 0x20, &program.to_le_bytes());
            ds_checksums(&mut ds);
            assert!(look(&ds, "nds").is_none(), "{program:#x}");
        }
    }

    #[test]
    fn a_mega_cd_disc_is_not_a_cartridge() {
        for mark in [&b"SEGADISCSYSTEM  "[..], b"SEGABOOTDISC    "] {
            let mut disc = vec![b' '; 0x200];
            put(&mut disc, 0, mark);
            put(&mut disc, 0x100, b"SEGA GENESIS    (C)TQ 1993.JAN");
            put(&mut disc, 0x150, b"TINY QUEST");
            let info = look(&disc, "iso").unwrap();
            assert_eq!(info.format, "Sega CD disc image");
            assert_eq!(info.facts[0].value, "TINY QUEST");
        }
    }

    fn roms() -> Vec<Fixture> {
        use AssetKind::Game;
        let ines = b"NES\x1A\x02\x00\x43\x00\0\0\0\0\0\0\0\0\xEA".to_vec();
        let nes2 = b"NES\x1A\x20\x10\x11\x08\x21\x01\0\0\x01\0\0\0\xEA".to_vec();
        let mut boy = vec![0; 0x200];
        put(&mut boy, 0x104, &GAME_BOY_LOGO);
        put(&mut boy, 0x134, b"TINY QUEST");
        put(&mut boy, 0x143, &[0x80]);
        put(&mut boy, 0x146, &[0x03, 0x1B, 0x05, 0x03]);
        let sum = boy[0x134..0x14D]
            .iter()
            .fold(0u8, |sum, b| sum.wrapping_sub(*b).wrapping_sub(1));
        boy[0x14D] = sum;
        let mut advance = vec![0; 0x200];
        put(&mut advance, 0, &[0x2E, 0, 0, 0xEA]);
        put(&mut advance, 0xA0, b"TINYQUEST\0\0\0ATQE01\x96");
        let sum = advance[0xA0..0xBD]
            .iter()
            .fold(0x19u8, |sum, b| sum.wrapping_add(*b));
        advance[0xBD] = sum.wrapping_neg();
        let ds = ds_file();
        let mut n64 = vec![0; 0x1000];
        put(&mut n64, 0, &[0x80, 0x37, 0x12, 0x40]);
        put(&mut n64, 0x20, b"TINY QUEST          ");
        put(&mut n64, 0x3B, b"NTQE\x01");
        let swapped = |step: usize| {
            let mut out = n64.clone();
            out.chunks_exact_mut(step).for_each(<[u8]>::reverse);
            out
        };
        let (v64, little) = (swapped(2), swapped(4));
        let mut mega = vec![b' '; 0x200];
        put(&mut mega, 0, &[0; 0x100]);
        put(&mut mega, 0x100, b"SEGA MEGA DRIVE (C)TQ 1993.JAN");
        put(&mut mega, 0x120, b"CHIISAI BOUKEN");
        put(&mut mega, 0x150, b"TINY   QUEST");
        put(&mut mega, 0x180, b"GM 00001234-00");
        put(&mut mega, 0x1F0, b"JU ");
        let mut snes = vec![0; 0x8000];
        put(
            &mut snes,
            0x7FC0,
            b"TINY QUEST           \x30\x02\x09\x03\x01",
        );
        put(&mut snes, 0x7FDC, &[0x34, 0x12, 0xCB, 0xED]);
        let mut copied = vec![0; 512];
        copied.extend_from_slice(&snes);

        const N64: [&[(&str, &str)]; 3] = [
            &[
                ("Title", "TINY QUEST"),
                ("Game code", "NTQE"),
                ("Region", "North America"),
                ("Revision", "1"),
                ("Byte order", "Big-endian (z64)"),
            ],
            &[
                ("Title", "TINY QUEST"),
                ("Game code", "NTQE"),
                ("Region", "North America"),
                ("Revision", "1"),
                ("Byte order", "Byte-swapped (v64)"),
            ],
            &[
                ("Title", "TINY QUEST"),
                ("Game code", "NTQE"),
                ("Region", "North America"),
                ("Revision", "1"),
                ("Byte order", "Little-endian (n64)"),
            ],
        ];
        let mut out = vec![
            fixture(
                Game,
                "nes",
                ines,
                "NES ROM (iNES)",
                &[
                    ("Mapper", "4"),
                    ("Program ROM", "32 KB"),
                    ("Graphics ROM", "None (uses RAM)"),
                    ("Mirroring", "Vertical"),
                    ("Battery save", "Yes"),
                ],
            ),
            fixture(
                Game,
                "nes",
                nes2,
                "NES ROM (NES 2.0)",
                &[
                    ("Mapper", "257"),
                    ("Submapper", "2"),
                    ("Program ROM", "4608 KB"),
                    ("Graphics ROM", "128 KB"),
                    ("Mirroring", "Vertical"),
                    ("Region", "PAL"),
                ],
            ),
            fixture(
                Game,
                "gbc",
                boy,
                "Game Boy Color ROM",
                &[
                    ("Title", "TINY QUEST"),
                    ("Runs on", "Game Boy and Game Boy Color"),
                    ("Cartridge", "MBC5"),
                    ("ROM size", "1 MB"),
                    ("Save RAM", "32 KB"),
                    ("Super Game Boy", "Supported"),
                ],
            ),
            fixture(
                Game,
                "gba",
                advance,
                "Game Boy Advance ROM",
                &[
                    ("Title", "TINYQUEST"),
                    ("Game code", "ATQE"),
                    ("Maker code", "01"),
                    ("Revision", "0"),
                ],
            ),
            fixture(
                Game,
                "nds",
                ds,
                "Nintendo DS ROM",
                &[
                    ("Title", "TINYQUEST"),
                    ("Game code", "ATQE"),
                    ("Maker code", "01"),
                    ("Cartridge size", "16 MB"),
                    ("Revision", "0"),
                ],
            ),
            fixture(
                Game,
                "md",
                mega,
                "Mega Drive ROM",
                &[
                    ("Title", "TINY QUEST"),
                    ("Japanese title", "CHIISAI BOUKEN"),
                    ("Serial number", "GM 00001234-00"),
                    ("Copyright", "(C)TQ 1993.JAN"),
                    ("Regions", "Japan, Americas"),
                    ("System", "SEGA MEGA DRIVE"),
                ],
            ),
            fixture(
                Game,
                "sfc",
                snes,
                "Super Nintendo ROM",
                &[
                    ("Title", "TINY QUEST"),
                    ("Memory layout", "LoROM"),
                    ("Stated ROM size", "512 KB"),
                    ("Save RAM", "8 KB"),
                    ("Region", "North America"),
                ],
            ),
            fixture(
                Game,
                "smc",
                copied,
                "Super Nintendo ROM",
                &[
                    ("Title", "TINY QUEST"),
                    ("Memory layout", "LoROM"),
                    ("Stated ROM size", "512 KB"),
                    ("Save RAM", "8 KB"),
                    ("Region", "North America"),
                    ("Copier header", "Yes"),
                ],
            ),
        ];
        for (bytes, facts) in [n64, v64, little].into_iter().zip(N64) {
            out.push(fixture(Game, "z64", bytes, "Nintendo 64 ROM", facts));
        }
        out
    }

    fn check(fixtures: Vec<Fixture>) {
        for item in fixtures {
            let info = look(&item.bytes, item.ext).unwrap_or_else(|| panic!("{}", item.format));
            assert_eq!((info.kind, info.format.as_str()), (item.kind, item.format));
            let facts: Vec<(&str, &str)> = info
                .facts
                .iter()
                .map(|fact| (fact.label.as_str(), fact.value.as_str()))
                .collect();
            assert_eq!(facts, item.facts, "{}", item.format);
            let entries: Vec<(&str, Option<u64>)> = info
                .listing
                .iter()
                .flat_map(|listing| &listing.entries)
                .map(|entry| (entry.name.as_str(), entry.size_bytes))
                .collect();
            assert_eq!(entries, item.listing, "{}", item.format);
            if let Some(listing) = info.listing {
                assert_eq!(
                    (listing.total, listing.truncated),
                    (Some(entries_len(&item)), false)
                );
            }
        }
    }

    fn entries_len(item: &Fixture) -> u64 {
        item.listing.len() as u64
    }

    #[test]
    fn model_facts() {
        check(models());
    }

    #[test]
    fn package_facts() {
        check(packages());
    }

    #[test]
    fn rom_facts() {
        check(roms());
    }

    #[test]
    fn damaged_files_do_not_panic() {
        for item in models().into_iter().chain(packages()).chain(roms()) {
            // Every length where headers are, then a sample of the padding.
            let len = item.bytes.len();
            for end in (0..len.min(1200)).chain((1200..len).step_by(97)) {
                look(&item.bytes[..end], item.ext);
            }
            let mut state = 0x2545_F491u32;
            for _ in 0..400 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let mut bad = item.bytes.clone();
                let at = (state >> 8) as usize % bad.len().min(1200);
                bad[at] = (state >> 24) as u8;
                look(&bad, item.ext);
            }
        }
    }

    #[test]
    fn long_listings_are_capped_and_say_so() {
        let mut wad = words(12, b"IWAD", &[(4, 600), (8, 12)]);
        wad.extend_from_slice(&vec![b'A'; 600 * 16]);
        let listing = look(&wad, "wad").unwrap().listing.unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert_eq!((listing.total, listing.truncated), (Some(600), true));
        // This header has no count, so a tree cut short leaves it unknown.
        let mut vpk = words(12, &[0x34, 0x12, 0xAA, 0x55], &[(4, 1), (8, 200)]);
        vpk.extend_from_slice(b"txt\0 \0a\0");
        vpk.extend_from_slice(&[0; 18]);
        vpk.extend_from_slice(b"b\0");
        let listing = look(&vpk, "vpk").unwrap().listing.unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!((listing.total, listing.truncated), (None, true));
        // A directory cut short still reports the count from the header.
        let mut pck = godot_file(2);
        pck.truncate(pck.len() - 1);
        let listing = look(&pck, "pck").unwrap().listing.unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!((listing.total, listing.truncated), (Some(2), true));
    }

    #[test]
    fn damaged_gltf_gives_no_counts() {
        for json in [
            r#"{"nodes":[{},{}"#,
            r#"{"nodes":[1,2]}}"#,
            r#"{"nodes":[1}]"#,
        ] {
            let info = look(&glb_file(json), "glb").unwrap();
            assert_eq!(info.facts.len(), 1, "only the version: {json}");
        }
        let deep = "[".repeat(100_000);
        assert!(gltf_outline(format!("{{\"a\":{deep}").as_bytes()).is_none());
    }

    #[test]
    fn unrelated_files_are_not_claimed() {
        let git_pack = b"PACK\0\0\0\x02\0\0\0\x03\x90\x0Ax\x9C";
        let aiff = b"FORM\0\0\0\x20AIFFCOMM\0\0\0\x12";
        let labview = b"RSRC\r\n\0\x03LVINLBVW\0\0\0\0\0\0\0\0\0\0\0\0";
        let zeros = vec![0u8; 0x1_0000];
        let ones = vec![0xFFu8; 0x1_0000];
        for file in [&git_pack[..], aiff, labview, &zeros, &ones] {
            for ext in [
                "", "pak", "stl", "sfc", "smc", "bsp", "bsa", "md", "gba", "nds", "assets", "res",
                "blend", "3ds", "wad", "ase", "gb",
            ] {
                assert!(look(file, ext).is_none(), "{ext}: {:?}", &file[..4]);
            }
        }
    }
}
