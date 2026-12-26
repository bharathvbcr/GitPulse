// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fonts: the names a designer gave them and how many glyphs they hold.

use super::field::{u16be, u16le, u32be, u32le};
use super::{AssetInspection, AssetKind, AssetPreview, Source};
use flate2::read::ZlibDecoder;
use std::io::Read;

/// Largest table read or inflated; a `name` table is a few KiB.
const MAX_TABLE: usize = 1024 * 1024;

pub(super) fn inspect(src: &mut Source, _ext: &str) -> Option<AssetInspection> {
    let head = src.head().to_vec();
    match head.get(..4)? {
        [0, 1, 0, 0] | b"true" => {
            let tables = sfnt_tables(src, 0)?;
            Some(sfnt(src, &tables, "TrueType font", "font/ttf"))
        }
        b"OTTO" => {
            let tables = sfnt_tables(src, 0).unwrap_or_default();
            Some(sfnt(src, &tables, "OpenType font", "font/otf"))
        }
        b"ttcf" => Some(collection(src, &head)),
        b"wOFF" => Some(woff(src, &head)),
        b"wOF2" => Some(woff2(&head)),
        b"\x01fcp" => pcf(src, &head),
        _ => eot(src, &head),
    }
}

fn font(format: &str, mime: &str, preview: AssetPreview) -> AssetInspection {
    AssetInspection::new(AssetKind::Font, format, mime).preview(preview)
}

/// Where a table lies. `packed` is its size in the file, which in a WOFF is
/// smaller than `size` when it is compressed.
struct Table {
    tag: [u8; 4],
    offset: u64,
    packed: u32,
    size: u32,
}

impl Table {
    /// The first `limit` bytes of the table, or all of it when smaller.
    fn read(&self, src: &mut Source, limit: usize) -> Option<Vec<u8>> {
        let want = usize::try_from(self.size).ok()?.min(limit).min(MAX_TABLE);
        if self.packed >= self.size {
            return src.read_at(self.offset, want);
        }
        let packed = usize::try_from(self.packed).ok()?;
        let raw = src.read_at(self.offset, packed.min(MAX_TABLE))?;
        let mut out = Vec::new();
        ZlibDecoder::new(raw.as_slice())
            .take(want as u64)
            .read_to_end(&mut out)
            .ok()?;
        (out.len() == want).then_some(out)
    }
}

/// The table directory at `pos`. The TrueType signature is only `00 01 00 00`,
/// so this answers `None` unless the directory reads like a font's.
fn sfnt_tables(src: &mut Source, pos: u64) -> Option<Vec<Table>> {
    let count = usize::from(u16be(&src.read_at(pos.checked_add(4)?, 2)?, 0)?);
    if !(1..=256).contains(&count) {
        return None;
    }
    let raw = src.read_at(pos.checked_add(12)?, count * 16)?;
    let mut tables = Vec::with_capacity(count);
    for entry in raw.as_chunks::<16>().0 {
        let tag: [u8; 4] = entry.get(..4)?.try_into().ok()?;
        if !tag.iter().all(|c| (b' '..=b'~').contains(c)) {
            return None;
        }
        let size = u32be(entry, 12)?;
        tables.push(Table {
            tag,
            offset: u32be(entry, 8)?.into(),
            packed: size,
            size,
        });
    }
    let known = |tag: &[u8; 4]| tables.iter().any(|t| &t.tag == tag);
    (known(b"cmap") || known(b"head") || known(b"name")).then_some(tables)
}

fn sfnt(src: &mut Source, tables: &[Table], format: &str, mime: &str) -> AssetInspection {
    let mut a = font(format, mime, AssetPreview::Font);
    table_facts(src, tables, &mut a);
    a
}

fn table_facts(src: &mut Source, tables: &[Table], a: &mut AssetInspection) {
    let mut read = |tag: &[u8; 4], limit: usize| {
        let table = tables.iter().find(|t| &t.tag == tag)?;
        table.read(src, limit)
    };
    if let Some(names) = read(b"name", MAX_TABLE).as_deref().and_then(Names::parse) {
        // 16 and 17 name the whole family; 1 and 2 split it into groups of
        // four for old applications.
        a.fact("Family", names.first(&[16, 1]));
        a.fact("Style", names.first(&[17, 2]));
        a.fact("Version", names.version());
    }
    if let Some(weight) = read(b"OS/2", 6).and_then(|t| u16be(&t, 4)) {
        a.fact("Weight", weight_text(weight.into()));
    }
    if let Some(glyphs @ 1..) = read(b"maxp", 6).and_then(|t| u16be(&t, 4)) {
        a.fact("Glyphs", glyphs.to_string());
    }
    if let Some(axes) = read(b"fvar", 4096).as_deref().and_then(axes) {
        a.fact("Variable axes", axes);
    }
}

fn weight_text(weight: u32) -> String {
    let name = match weight {
        100 => "Thin",
        200 => "Extra light",
        300 => "Light",
        400 => "Regular",
        500 => "Medium",
        600 => "Semibold",
        700 => "Bold",
        800 => "Extra bold",
        900 => "Black",
        1..=1000 => return weight.to_string(),
        _ => return String::new(),
    };
    format!("{weight} ({name})")
}

/// Bytes of one name or property worth decoding, far more than a fact keeps.
/// Many records can point at one huge string, so each must stay cheap.
const MAX_NAME: usize = 1024;
/// Name records looked at; large variable fonts have a few thousand.
const MAX_NAME_RECORDS: usize = 4096;

struct Names<'a> {
    table: &'a [u8],
    records: &'a [[u8; 12]],
    strings: usize,
}

impl<'a> Names<'a> {
    fn parse(table: &'a [u8]) -> Option<Self> {
        let count = usize::from(u16be(table, 2)?).min(MAX_NAME_RECORDS);
        let strings = usize::from(u16be(table, 4)?);
        let end = (6 + count * 12).min(table.len());
        let records = table.get(6..end)?.as_chunks().0;
        Some(Self {
            table,
            records,
            strings,
        })
    }

    /// The first of `ids` that has text, in English when there is a choice.
    fn first(&self, ids: &[u16]) -> String {
        ids.iter().find_map(|id| self.text(*id)).unwrap_or_default()
    }

    fn version(&self) -> String {
        let text = self.first(&[5]);
        // "Version 2.37; hinted": what follows is the tool that built it.
        let text = text.strip_prefix("Version ").unwrap_or(&text);
        text.split(';').next().unwrap_or_default().to_string()
    }

    fn text(&self, id: u16) -> Option<String> {
        let mut best: Option<(u8, String)> = None;
        for record in self.records {
            if u16be(record, 6) != Some(id) {
                continue;
            }
            let (platform, encoding, language) =
                (u16be(record, 0)?, u16be(record, 2)?, u16be(record, 4)?);
            let rank = match (platform, encoding, language) {
                (3, 0 | 1 | 10, 0x409) => 4,
                (0, _, _) => 3,
                (3, 0 | 1 | 10, _) => 2,
                (1, 0, 0) => 1,
                _ => continue,
            };
            if best.as_ref().is_some_and(|(r, _)| *r >= rank) {
                continue;
            }
            let start = self.strings + usize::from(u16be(record, 10)?);
            let Some(raw) = self
                .table
                .get(start..start + usize::from(u16be(record, 8)?))
            else {
                continue;
            };
            let raw = raw.get(..MAX_NAME).unwrap_or(raw);
            let text = if platform == 1 {
                // MacRoman agrees with ASCII; past it this would guess.
                if !raw.is_ascii() {
                    continue;
                }
                String::from_utf8_lossy(raw).into_owned()
            } else {
                utf16(raw, u16::from_be_bytes)
            };
            if !text.trim().is_empty() {
                best = Some((rank, text));
            }
        }
        best.map(|(_, text)| text)
    }
}

fn utf16(raw: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = raw.as_chunks::<2>().0.iter().map(|b| unit(*b));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// `Weight 100 to 900, Width 75 to 100`.
fn axes(fvar: &[u8]) -> Option<String> {
    let start = usize::from(u16be(fvar, 4)?);
    let count = usize::from(u16be(fvar, 8)?).min(64);
    let size = usize::from(u16be(fvar, 10)?);
    if size < 20 {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..count {
        let Some(axis) = fvar.get(start + i * size..start + i * size + 20) else {
            break;
        };
        let tag = String::from_utf8_lossy(axis.get(..4)?).trim().to_string();
        let name = match tag.as_str() {
            "wght" => "Weight",
            "wdth" => "Width",
            "slnt" => "Slant",
            "ital" => "Italic",
            "opsz" => "Optical size",
            other => other,
        };
        let value = |at| Some(f64::from(u32be(axis, at)?.cast_signed()) / 65_536.0);
        let round = |v: f64| (v * 100.0).round() / 100.0;
        let (low, high) = (round(value(4)?), round(value(12)?));
        out.push(format!("{name} {low} to {high}"));
    }
    (!out.is_empty()).then(|| out.join(", "))
}

fn collection(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = font("Font collection", "font/collection", AssetPreview::None);
    let Some(count) = u32be(head, 8).filter(|n| (1..=10_000).contains(n)) else {
        return a;
    };
    a.fact("Fonts", count.to_string());
    let mut families: Vec<String> = Vec::new();
    for i in 0..count.min(16) as usize {
        let Some(tables) = u32be(head, 12 + i * 4).and_then(|at| sfnt_tables(src, at.into()))
        else {
            continue;
        };
        let name = tables
            .iter()
            .find(|t| &t.tag == b"name")
            .and_then(|t| t.read(src, MAX_TABLE));
        if let Some(names) = name.as_deref().and_then(Names::parse) {
            let family = names.first(&[16, 1]);
            if !family.is_empty() && !families.contains(&family) {
                families.push(family);
            }
        }
    }
    a.fact("Families", families.join(", "));
    a
}

/// What the wrapped font is, for the two web formats.
fn outlines(flavour: Option<&[u8]>) -> &'static str {
    match flavour {
        Some([0, 1, 0, 0] | b"true") => "TrueType",
        Some(b"OTTO") => "OpenType (CFF)",
        Some(b"ttcf") => "Collection",
        _ => "",
    }
}

fn woff(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = font("WOFF font", "font/woff", AssetPreview::Font);
    let count = usize::from(u16be(head, 12).unwrap_or(0)).min(256);
    let raw = src.read_up_to(44, count * 20);
    let mut tables = Vec::with_capacity(count);
    for entry in raw.as_chunks::<20>().0 {
        if let (Some(Ok(tag)), Some(offset), Some(packed), Some(size)) = (
            entry.get(..4).map(TryInto::try_into),
            u32be(entry, 4),
            u32be(entry, 8),
            u32be(entry, 12),
        ) {
            tables.push(Table {
                tag,
                offset: offset.into(),
                packed,
                size,
            });
        }
    }
    table_facts(src, &tables, &mut a);
    a.fact("Outlines", outlines(head.get(4..8)));
    a
}

/// The tables are one Brotli stream, so only the header can be read.
fn woff2(head: &[u8]) -> AssetInspection {
    let mut a = font("WOFF2 font", "font/woff2", AssetPreview::Font);
    a.fact("Outlines", outlines(head.get(4..8)));
    if let Some(tables @ 1..) = u16be(head, 12) {
        a.fact("Tables", tables.to_string());
    }
    if let Some(size @ 1..) = u32be(head, 16) {
        a.fact(
            "Unpacked size",
            format!("about {:.1} KiB", f64::from(size) / 1024.0),
        );
    }
    a
}

/// Embedded OpenType: its magic number sits at offset 34, so the stated file
/// size has to agree as well.
fn eot(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if u16le(head, 34)? != 0x504C
        || u64::from(u32le(head, 0)?) != src.len()
        || !matches!(u32le(head, 8)?, 0x0001_0000 | 0x0002_0001 | 0x0002_0002)
    {
        return None;
    }
    let mut a = font(
        "Embedded OpenType font",
        "application/vnd.ms-fontobject",
        AssetPreview::None,
    );
    // Family then style, each a byte length, UTF-16 text and two pad bytes.
    let mut at = 82usize;
    for label in ["Family", "Style"] {
        let Some(len) = u16le(head, at).map(usize::from) else {
            break;
        };
        let Some(raw) = head.get(at + 2..at + 2 + len) else {
            break;
        };
        a.fact(label, utf16(raw, u16::from_le_bytes));
        at += len + 4;
    }
    a.fact("Weight", weight_text(u32le(head, 28)?));
    Some(a)
}

/// The X11 bitmap font, whose names are in its properties table.
fn pcf(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let count = usize::try_from(u32le(head, 4)?).ok()?;
    if !(1..=64).contains(&count) {
        return None;
    }
    let mut a = font(
        "PCF bitmap font",
        "application/x-font-pcf",
        AssetPreview::None,
    );
    let raw = src.read_up_to(8, count * 16);
    let find = |kind: u32| {
        let mut entries = raw.as_chunks::<16>().0.iter();
        let entry = entries.find(|e| u32le(*e, 0) == Some(kind))?;
        Some((u32le(entry, 8)?, u32le(entry, 12)?))
    };
    if let Some((size, offset)) = find(1) {
        let table = src.read_up_to(offset.into(), (size as usize).min(MAX_TABLE));
        for (label, key) in [
            ("Family", "FAMILY_NAME"),
            ("Weight", "WEIGHT_NAME"),
            ("Foundry", "FOUNDRY"),
        ] {
            a.fact(label, pcf_property(&table, key).unwrap_or_default());
        }
    }
    // The metrics table opens with its format, then the number of glyphs.
    if let Some((_, offset)) = find(4) {
        let table = src.read_up_to(offset.into(), 8);
        let format = u32le(&table, 0).unwrap_or(0);
        let glyphs = match (format & 0x100 != 0, format & 4 != 0) {
            (true, true) => u16be(&table, 4).map(u32::from),
            (true, false) => u16le(&table, 4).map(u32::from),
            (false, true) => u32be(&table, 4),
            (false, false) => u32le(&table, 4),
        };
        if let Some(glyphs @ 1..=0xFFFF) = glyphs {
            a.fact("Glyphs", glyphs.to_string());
        }
    }
    Some(a)
}

fn pcf_property(table: &[u8], key: &str) -> Option<String> {
    let word = if u32le(table, 0)? & 4 != 0 {
        u32be
    } else {
        u32le
    };
    let count = usize::try_from(word(table, 4)?).ok()?.min(4096);
    // Records are 9 bytes, padded to 4, then the length of the strings.
    let strings = (8 + count * 9).next_multiple_of(4) + 4;
    let text = |at: u32| {
        let rest = table.get(strings.checked_add(at as usize)?..)?;
        let rest = rest.get(..MAX_NAME).unwrap_or(rest);
        rest.get(..rest.iter().position(|b| *b == 0)?)
    };
    (0..count).find_map(|i| {
        let at = 8 + i * 9;
        if table.get(at + 4)? != &1 || text(word(table, at)?)? != key.as_bytes() {
            return None;
        }
        text(word(table, at + 5)?).map(|value| String::from_utf8_lossy(value).into_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::{Cursor, Write};

    fn run(bytes: &[u8]) -> Option<AssetInspection> {
        let mut file = Cursor::new(bytes.to_vec());
        inspect(&mut Source::new(&mut file).unwrap(), "")
    }

    fn seen(bytes: &[u8]) -> String {
        let a = run(bytes).expect("recognised");
        let mut out = format!("{} {:?}", a.format, a.preview);
        for f in a.facts {
            out.push_str(&format!("|{}={}", f.label, f.value));
        }
        out
    }

    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_be_bytes).collect()
    }

    fn name_table() -> Vec<u8> {
        // Platform, encoding, language, name, bytes; the first loses to the
        // English one that follows it.
        let names: [(u16, u16, u16, u16, Vec<u8>); 6] = [
            (1, 0, 0, 1, b"Mac name".to_vec()),
            (3, 1, 0x407, 1, wide("Probe Deutsch")),
            (3, 1, 0x409, 1, wide("Probe Sans Bold")),
            (3, 1, 0x409, 2, wide("Regular")),
            (3, 1, 0x409, 5, wide("Version 1.250; built today")),
            (3, 1, 0x409, 16, wide("Probe Sans")),
        ];
        let mut out = cat(&[&[0, 0], &6u16.to_be_bytes(), &78u16.to_be_bytes()]);
        let mut strings = Vec::new();
        for (platform, encoding, language, id, text) in names {
            for v in [
                platform,
                encoding,
                language,
                id,
                text.len() as u16,
                strings.len() as u16,
            ] {
                out.extend(v.to_be_bytes());
            }
            strings.extend(text);
        }
        out.extend(strings);
        out
    }

    fn tables() -> Vec<(&'static [u8; 4], Vec<u8>)> {
        let axis = |tag: &[u8], low: i32, high: i32| {
            cat(&[
                tag,
                &(low << 16).to_be_bytes(),
                &(low << 16).to_be_bytes(),
                &(high << 16).to_be_bytes(),
                &[0; 4],
            ])
        };
        vec![
            (b"OS/2", vec![0, 4, 0, 0, 2, 188, 0, 0]),
            (
                b"fvar",
                cat(&[
                    &[0, 1, 0, 0, 0, 16, 0, 2, 0, 2, 0, 20, 0, 0, 0, 0],
                    &axis(b"wght", 100, 900),
                    &axis(b"slnt", -10, 0),
                ]),
            ),
            (b"maxp", vec![0, 1, 0, 0, 4, 210]),
            (b"name", name_table()),
        ]
    }

    fn sfnt_file(magic: &[u8], base: usize) -> Vec<u8> {
        let tables = tables();
        let mut out = cat(&[magic, &(tables.len() as u16).to_be_bytes(), &[0; 6]]);
        let mut at = base + 12 + tables.len() * 16;
        for (tag, body) in &tables {
            out.extend(cat(&[
                *tag,
                &[0; 4],
                &(at as u32).to_be_bytes(),
                &(body.len() as u32).to_be_bytes(),
            ]));
            at += body.len();
        }
        for (_, body) in &tables {
            out.extend(body);
        }
        out
    }

    fn woff_file() -> Vec<u8> {
        let tables = tables();
        let mut out = cat(&[
            b"wOFFOTTO\0\0\0\0",
            &(tables.len() as u16).to_be_bytes(),
            &[0; 30],
        ]);
        let mut at = 44 + tables.len() * 20;
        let mut data = Vec::new();
        for (tag, body) in &tables {
            let mut z = ZlibEncoder::new(Vec::new(), Compression::best());
            z.write_all(body).unwrap();
            let packed = z.finish().unwrap();
            // A table that does not shrink is stored as it is.
            let packed = if packed.len() < body.len() {
                packed
            } else {
                body.clone()
            };
            out.extend(cat(&[
                *tag,
                &(at as u32).to_be_bytes(),
                &(packed.len() as u32).to_be_bytes(),
                &(body.len() as u32).to_be_bytes(),
                &[0; 4],
            ]));
            at += packed.len();
            data.extend(packed);
        }
        out.extend(data);
        out
    }

    fn ttc_file() -> Vec<u8> {
        cat(&[
            b"ttcf\0\x01\0\0",
            &2u32.to_be_bytes(),
            &20u32.to_be_bytes(),
            &20u32.to_be_bytes(),
            &sfnt_file(&[0, 1, 0, 0], 20),
        ])
    }

    fn woff2_file() -> Vec<u8> {
        cat(&[
            b"wOF2\0\x01\0\0\0\0\0\0",
            &[0, 14, 0, 0],
            &5120u32.to_be_bytes(),
            &[0; 28],
        ])
    }

    fn eot_file() -> Vec<u8> {
        let text = |s: &str| {
            let raw: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
            cat(&[&(raw.len() as u16).to_le_bytes(), &raw, &[0, 0]])
        };
        let mut out = cat(&[&[0; 82], &text("Probe Sans"), &text("Bold")]);
        out[8..12].copy_from_slice(&0x0002_0001u32.to_le_bytes());
        out[28..32].copy_from_slice(&700u32.to_le_bytes());
        out[34..36].copy_from_slice(&0x504Cu16.to_le_bytes());
        let len = out.len() as u32;
        out[..4].copy_from_slice(&len.to_le_bytes());
        out
    }

    fn pcf_file() -> Vec<u8> {
        let strings = b"FAMILY_NAME\0Fixed\0";
        let table = cat(&[
            &4u32.to_le_bytes(),
            &1u32.to_be_bytes(),
            &[0, 0, 0, 0, 1, 0, 0, 0, 12],
            &[0; 3],
            &(strings.len() as u32).to_be_bytes(),
            strings,
        ]);
        cat(&[
            b"\x01fcp",
            &2u32.to_le_bytes(),
            &cat(&[&1u32.to_le_bytes(), &4u32.to_le_bytes()]),
            &(table.len() as u32).to_le_bytes(),
            &40u32.to_le_bytes(),
            &cat(&[&4u32.to_le_bytes(), &[0; 4], &8u32.to_le_bytes()]),
            &(40 + table.len() as u32).to_le_bytes(),
            &table,
            &0x104u32.to_le_bytes(),
            &[1, 0, 0, 0],
        ])
    }

    const FACTS: &str = "|Family=Probe Sans|Style=Regular|Version=1.250|Weight=700 (Bold)|Glyphs=1234|Variable axes=Weight 100 to 900, Slant -10 to 0";

    #[test]
    fn plain_and_compressed_fonts_state_the_same_facts() {
        assert_eq!(
            seen(&sfnt_file(&[0, 1, 0, 0], 0)),
            format!("TrueType font Font{FACTS}")
        );
        assert_eq!(
            seen(&sfnt_file(b"OTTO", 0)),
            format!("OpenType font Font{FACTS}")
        );
        assert_eq!(
            seen(&woff_file()),
            format!("WOFF font Font{FACTS}|Outlines=OpenType (CFF)")
        );
    }

    #[test]
    fn other_containers() {
        assert_eq!(
            seen(&ttc_file()),
            "Font collection None|Fonts=2|Families=Probe Sans"
        );
        assert_eq!(
            seen(&woff2_file()),
            "WOFF2 font Font|Outlines=TrueType|Tables=14|Unpacked size=about 5.0 KiB"
        );
        assert_eq!(
            seen(&eot_file()),
            "Embedded OpenType font None|Family=Probe Sans|Style=Bold|Weight=700 (Bold)"
        );
        assert_eq!(
            seen(&pcf_file()),
            "PCF bitmap font None|Family=Fixed|Glyphs=256"
        );
    }

    #[test]
    fn four_common_bytes_are_not_a_font() {
        assert!(run(&[0, 1, 0, 0]).is_none());
        assert!(run(&cat(&[&[0, 1, 0, 0, 0, 1], &[0; 64]])).is_none());
        assert!(run(&[7; 200]).is_none());
        assert!(run(b"").is_none());
    }

    #[test]
    fn an_inflated_table_stays_bounded() {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::best());
        z.write_all(&vec![0; 8 * MAX_TABLE]).unwrap();
        let raw = z.finish().unwrap();
        let table = Table {
            tag: *b"name",
            offset: 0,
            packed: raw.len() as u32,
            size: 8 * MAX_TABLE as u32,
        };
        let mut file = Cursor::new(raw);
        let out = table.read(&mut Source::new(&mut file).unwrap(), usize::MAX);
        assert_eq!(out.map(|o| o.len()), Some(MAX_TABLE));
    }

    /// Every record points at the same huge string, which took 15 s to read.
    #[test]
    fn shared_huge_strings_stay_cheap() {
        let records = 10_922u16;
        let mut name = cat(&[&[0, 0], &records.to_be_bytes(), &[0xFF, 0xFF]]);
        for i in 0..records {
            for v in [
                3u16,
                1,
                0x409,
                if i % 2 == 0 { 1 } else { 16 },
                65_534,
                65_535,
            ] {
                name.extend(v.to_be_bytes());
            }
        }
        name.resize(65_535, 0);
        name.extend([0, 0x20].repeat(66_000));
        let names = Names::parse(&name).unwrap();
        assert_eq!(names.records.len(), MAX_NAME_RECORDS);
        let started = std::time::Instant::now();
        for _ in 0..16 {
            assert_eq!(names.first(&[16, 1]), "");
        }

        let count = 4096u32;
        let mut pcf = cat(&[&[0; 4], &count.to_le_bytes()]);
        for _ in 0..count {
            pcf.extend([0, 0, 0, 0, 1, 0, 0, 0, 0]);
        }
        pcf.resize(pcf.len().next_multiple_of(4) + 4, 0);
        pcf.resize(1024 * 1024, b'x');
        assert_eq!(pcf_property(&pcf, "FAMILY_NAME"), None);
        // Seconds without the cap, even in release; generous for a debug build.
        assert!(started.elapsed().as_secs() < 8, "{:?}", started.elapsed());
    }

    #[test]
    fn damage_never_panics() {
        let files = [
            sfnt_file(&[0, 1, 0, 0], 0),
            woff_file(),
            ttc_file(),
            woff2_file(),
            eot_file(),
            pcf_file(),
        ];
        let mut seed = 0x9E37_79B9u32;
        for file in files {
            for n in 0..file.len() {
                run(&file[..n]);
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
                run(&bad);
            }
        }
    }
}
