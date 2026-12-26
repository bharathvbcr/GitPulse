// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Executables and compiled code, documents that are not ZIPs, and data files
//! such as databases and captures.

use super::field::{u16be, u16le, u32be, u32le, u64be, u64le};
use super::{AssetInspection, AssetKind, Source};

/// Longest chain of records, sections or objects followed.
const MAX_STEPS: usize = 4096;
/// Largest table read whole.
const MAX_TABLE: usize = 1024 * 1024;

pub(super) fn inspect(src: &mut Source, ext: &str) -> Option<AssetInspection> {
    let head = src.head().to_vec();
    match head.get(..4)? {
        b"\x7FELF" => return elf(src, &head),
        [b'M', b'Z', ..] => return pe(src, &head, ext),
        [0xCE | 0xCF, 0xFA, 0xED, 0xFE] | [0xFE, 0xED, 0xFA, 0xCE | 0xCF] => {
            return Some(mach_o(src, &head));
        }
        [0xCA, 0xFE, 0xBA, 0xBE | 0xBF] => {
            return universal(src, &head).or_else(|| java_class(src, &head));
        }
        b"\0asm" => return wasm(src, &head),
        b"dex\n" => return dex(&head),
        b"BC\xC0\xDE" => return Some(program("LLVM bitcode", "application/x-llvm-bitcode")),
        [0xDE, 0xC0, 0x17, 0x0B] => return llvm_wrapper(src, &head),
        b"%PDF" => return Some(pdf(src, &head)),
        [0x37, 0x7F, 0x06, 0x82 | 0x83] => return sqlite_wal(src, &head),
        b"PAR1" => return parquet(src),
        b"PACK" => return git_pack(&head),
        b"\xFFtOc" => return git_pack_index(src, &head),
        b"DIRC" => return git_index(&head),
        b"\0\0\0\x01" if head.get(4..8) == Some(b"Bud1") => {
            return Some(data("macOS folder settings", "application/octet-stream"));
        }
        [0x4C, 0, 0, 0] => return shortcut(src, &head),
        [0xD4, 0xC3, 0xB2, 0xA1] | [0x4D, 0x3C, 0xB2, 0xA1] => return pcap(&head, true),
        [0xA1, 0xB2, 0xC3, 0xD4] | [0xA1, 0xB2, 0x3C, 0x4D] => return pcap(&head, false),
        [0x0A, 0x0D, 0x0D, 0x0A] => return pcapng(src, &head),
        _ => {}
    }
    if head.starts_with(b"SQLite format 3\0") {
        Some(sqlite(src, &head))
    } else if head.starts_with(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        Some(ole(src, &head))
    } else if head.starts_with(b"\x93NUMPY") {
        Some(npy(src, &head))
    } else if head.starts_with(b"bplist") {
        plist(src, &head)
    } else {
        hdf5(&head).or_else(|| python_bytecode(&head, ext))
    }
}

fn program(format: &str, mime: &str) -> AssetInspection {
    AssetInspection::new(AssetKind::Program, format, mime)
}

fn data(format: &str, mime: &str) -> AssetInspection {
    AssetInspection::new(AssetKind::Data, format, mime)
}

/// A field reader for one byte order.
type Read16 = fn(&[u8], usize) -> Option<u16>;
type Read32 = fn(&[u8], usize) -> Option<u32>;
type Read64 = fn(&[u8], usize) -> Option<u64>;

fn readers(little: bool) -> (Read16, Read32, Read64) {
    if little {
        (u16le, u32le, u64le)
    } else {
        (u16be, u32be, u64be)
    }
}

/// `raw` up to its first NUL, as text.
fn c_text(raw: &[u8]) -> String {
    let raw = raw.split(|b| *b == 0).next().unwrap_or_default();
    String::from_utf8_lossy(raw).into_owned()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

// ------------------------------------------------------- Executables

fn elf(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let wide = match head.get(4)? {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little = match head.get(5)? {
        1 => true,
        2 => false,
        _ => return None,
    };
    let (r16, r32, r64) = readers(little);
    let mut a = program("ELF file", "application/x-elf");
    let (Some(kind), Some(machine)) = (r16(head, 16), r16(head, 18)) else {
        return Some(a);
    };
    let word = |b: &[u8], narrow: usize, broad: usize| {
        if wide {
            r64(b, broad)
        } else {
            r32(b, narrow).map(u64::from)
        }
    };
    let half = |narrow, broad| r16(head, if wide { broad } else { narrow });

    let (mut interpreter, mut dynamic, mut runs) = (None, None, false);
    let programs = (|| {
        let size = usize::from(half(42, 54)?);
        let count = usize::from(half(44, 56)?).min(512);
        let raw = src.read_at(word(head, 28, 32)?, size * count)?;
        (size >= 32).then_some((raw, size))
    })();
    if let Some((raw, size)) = &programs {
        for entry in raw.chunks_exact(*size) {
            match r32(entry, 0) {
                Some(2) => {
                    let at = word(entry, 4, 8).unwrap_or(0);
                    let len = word(entry, 16, 32).unwrap_or(0);
                    dynamic = Some(src.read_up_to(at, len.min(65_536) as usize));
                }
                Some(3) => {
                    if let (Some(at), Some(len)) = (word(entry, 4, 8), word(entry, 16, 32)) {
                        interpreter = Some(c_text(&src.read_up_to(at, len.min(4096) as usize)));
                    }
                }
                _ => {}
            }
        }
    }
    // A position-independent program is stored as a shared object. A flag in
    // its dynamic table tells; before linkers set it, naming a loader but no
    // library name did. (The C library names a loader too.)
    if let Some(table) = &dynamic {
        let step = if wide { 16 } else { 8 };
        let value = |tag: u64| {
            table
                .chunks_exact(step)
                .find(|e| word(e, 0, 0) == Some(tag))
                .and_then(|e| word(e, 4, 8))
        };
        let named = interpreter.as_ref().is_some_and(|p| p.starts_with('/'));
        let flagged = value(0x6FFF_FFFB).is_some_and(|flags| flags & 0x0800_0000 != 0);
        runs = flagged || (named && value(14).is_none());
    }
    a.format = match kind {
        1 => "ELF object file",
        2 => "ELF executable",
        3 if runs => "ELF executable",
        3 => "ELF shared object",
        4 => "ELF core dump",
        _ => "ELF file",
    }
    .into();
    let name = match machine {
        2 | 18 | 43 => "SPARC",
        3 => "x86",
        8 => "MIPS",
        20 => "PowerPC",
        21 => "PowerPC 64",
        22 => "IBM Z",
        40 => "ARM",
        50 => "Itanium",
        62 => "x86-64",
        83 => "AVR",
        94 => "Xtensa",
        183 => "ARM64",
        190 => "NVIDIA CUDA",
        224 => "AMD GPU",
        243 => "RISC-V",
        247 => "eBPF",
        258 => "LoongArch",
        _ => "",
    };
    let bits = if wide { "64-bit" } else { "32-bit" };
    let order = if little { "" } else { ", big-endian" };
    a.fact(
        "Architecture",
        if name.is_empty() {
            format!("Machine {machine}, {bits}{order}")
        } else {
            format!("{name}, {bits}{order}")
        },
    );
    if programs.is_some() && (kind == 2 || runs) {
        // A file split off to hold only debug data keeps the program headers
        // but not what they point at.
        match interpreter {
            None => a.fact("Linking", "Static"),
            Some(path) if path.starts_with('/') => {
                a.fact("Linking", "Dynamic");
                a.fact("Interpreter", path);
            }
            Some(_) => {}
        }
    }
    if let (Some(at), Some(size), Some(count), Some(names)) = (
        word(head, 32, 40),
        half(46, 58).map(usize::from),
        half(48, 60).map(usize::from),
        half(50, 62).map(usize::from),
    ) {
        let raw = src.read_at(at, size * count).filter(|_| size >= 40);
        if let Some(raw) = raw.filter(|r| !r.is_empty()) {
            let sections = || raw.chunks_exact(size);
            let strings = sections()
                .nth(names)
                .and_then(|s| Some((word(s, 16, 24)?, usize::try_from(word(s, 20, 32)?).ok()?)))
                .map(|(at, len)| src.read_up_to(at, len.min(MAX_TABLE)))
                .unwrap_or_default();
            if sections().any(|s| r32(s, 4) == Some(2)) {
                a.fact("Symbols", "Included");
            } else if kind != 1 {
                a.fact("Symbols", "Stripped");
            }
            if find(&strings, b".debug_info\0").is_some() {
                a.fact("Debug info", "Included");
            }
        }
    }
    Some(a)
}

fn pe(src: &mut Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    let at = u32le(head, 0x3C)?;
    let header = src.read_up_to(at.into(), 24 + 240);
    if !header.starts_with(b"PE\0\0") {
        return dos(src, head, ext);
    }
    let library = u16le(&header, 22).is_some_and(|c| c & 0x2000 != 0);
    let mut a = program(
        if library {
            "Windows library"
        } else {
            "Windows executable"
        },
        "application/vnd.microsoft.portable-executable",
    );
    let machine = match u16le(&header, 4) {
        Some(0x014C) => "x86",
        Some(0x8664) => "x86-64",
        Some(0xAA64) => "ARM64",
        Some(0x01C0 | 0x01C2 | 0x01C4) => "ARM",
        Some(0x0200) => "Itanium",
        Some(0x0EBC) => "EFI byte code",
        Some(0x5032) => "RISC-V 32",
        Some(0x5064) => "RISC-V 64",
        _ => "",
    };
    a.fact("Architecture", machine);
    let wide = match u16le(&header, 24) {
        Some(0x10B) => false,
        Some(0x20B) => true,
        _ => return Some(a),
    };
    let subsystem = u16le(&header, 24 + 68);
    if matches!(subsystem, Some(10..=13)) {
        a.format = "UEFI program".into();
    }
    a.fact(
        "Subsystem",
        match subsystem {
            Some(1) => "Native (driver or system)",
            Some(2) => "Windows desktop",
            Some(3) => "Windows console",
            Some(7) => "POSIX console",
            Some(9) => "Windows CE",
            Some(10) => "EFI application",
            Some(11) => "EFI boot driver",
            Some(12) => "EFI runtime driver",
            Some(13) => "EFI ROM",
            Some(14) => "Xbox",
            Some(16) => "Boot application",
            _ => "",
        },
    );
    let directories = 24 + if wide { 112 } else { 96 };
    let count = u32le(&header, directories - 4).unwrap_or(0) as usize;
    let present = |index: usize| {
        let size = u32le(&header, directories + index * 8 + 4);
        index < count && size.is_some_and(|n| n > 0)
    };
    if present(14) {
        a.fact(".NET", "Yes");
    }
    if present(4) {
        a.fact("Signature", "Present, not checked");
    }
    if let Some(sections @ 1..=96) = u16le(&header, 6) {
        a.fact("Sections", sections.to_string());
    }
    Some(a)
}

/// `MZ` is two letters, so a DOS program needs its extension and a page count
/// that fits the file. Newer formats put their relocations at 0x40 or later.
fn dos(src: &Source, head: &[u8], ext: &str) -> Option<AssetInspection> {
    let (last, pages) = (u16le(head, 2)?, u16le(head, 4)?);
    let size = u64::from(pages) * 512;
    let plausible = matches!(ext, "exe" | "com")
        && last < 512
        && pages > 0
        && size <= src.len().saturating_add(511)
        && u16le(head, 8)? >= 2
        && u16le(head, 0x18)? < 0x40;
    plausible.then(|| program("DOS executable", "application/x-dosexec"))
}

fn cpu_name(cpu: u32, subtype: u32) -> &'static str {
    match cpu {
        7 => "x86",
        0x0100_0007 => "x86-64",
        12 => "ARM",
        0x0100_000C if subtype & 0xFF_FFFF == 2 => "ARM64e",
        0x0100_000C => "ARM64",
        0x0200_000C => "ARM64 (32-bit pointers)",
        18 => "PowerPC",
        0x0100_0012 => "PowerPC 64",
        _ => "",
    }
}

fn mach_o(src: &mut Source, head: &[u8]) -> AssetInspection {
    let little = head.get(3) == Some(&0xFE);
    let wide = head.first() == Some(&0xCF) || head.get(3) == Some(&0xCF);
    let (_, r32, _) = readers(little);
    let mut a = program("Mach-O file", "application/x-mach-binary");
    a.format = match r32(head, 12) {
        Some(1) => "Mach-O object file",
        Some(2) => "Mach-O executable",
        Some(4) => "Mach-O core dump",
        Some(6) => "Mach-O library",
        Some(7) => "Mach-O dynamic linker",
        Some(8) => "Mach-O bundle",
        Some(10) => "Mach-O debug symbols",
        Some(11) => "Mach-O kernel extension",
        _ => "Mach-O file",
    }
    .into();
    if let (Some(cpu), Some(subtype)) = (r32(head, 4), r32(head, 8)) {
        a.fact("Architecture", cpu_name(cpu, subtype));
    }
    let (Some(count), Some(size)) = (r32(head, 16), r32(head, 20)) else {
        return a;
    };
    let start = if wide { 32 } else { 28 };
    let commands = src.read_up_to(start, (size as usize).min(MAX_TABLE));
    let (mut at, mut signed) = (0usize, false);
    for _ in 0..count.min(MAX_STEPS as u32) {
        let (Some(kind), Some(len @ 8..)) = (r32(&commands, at), r32(&commands, at + 4)) else {
            break;
        };
        let system = match kind {
            0x24 => Some(("macOS", 8)),
            0x25 => Some(("iOS", 8)),
            0x2F => Some(("tvOS", 8)),
            0x30 => Some(("watchOS", 8)),
            0x32 => Some((platform(r32(&commands, at + 8)), 12)),
            0x1D => {
                signed = true;
                None
            }
            _ => None,
        };
        if let Some((name, version)) = system {
            if let Some(v) = r32(&commands, at + version).filter(|_| !name.is_empty()) {
                let version = format!("{}.{}", v >> 16, v >> 8 & 0xFF);
                a.fact("Minimum system", format!("{name} {version}"));
            }
        }
        at = at.saturating_add(len as usize);
    }
    if signed {
        a.fact("Signature", "Present, not checked");
    }
    a
}

fn platform(id: Option<u32>) -> &'static str {
    match id {
        Some(1) => "macOS",
        Some(2) => "iOS",
        Some(3) => "tvOS",
        Some(4) => "watchOS",
        Some(5) => "bridgeOS",
        Some(6) => "Mac Catalyst",
        Some(7) => "iOS Simulator",
        Some(8) => "tvOS Simulator",
        Some(9) => "watchOS Simulator",
        Some(10) => "DriverKit",
        Some(11) => "visionOS",
        Some(12) => "visionOS Simulator",
        _ => "",
    }
}

/// A universal binary shares its signature with a Java class. Its second word
/// is a small count of slices, where a class has a version of 45 or more, and
/// every slice has to lie inside the file.
fn universal(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let wide = head.get(3) == Some(&0xBF);
    let count = u32be(head, 4).filter(|n| (1..45).contains(n))? as usize;
    let size = if wide { 32 } else { 20 };
    let mut names = Vec::new();
    for slice in head.get(8..8 + count * size)?.chunks_exact(size) {
        let (offset, len) = if wide {
            (u64be(slice, 8)?, u64be(slice, 16)?)
        } else {
            (u32be(slice, 8)?.into(), u32be(slice, 12)?.into())
        };
        if offset < 8 || offset.checked_add(len)? > src.len() {
            return None;
        }
        let name = cpu_name(u32be(slice, 0)?, u32be(slice, 4)?);
        names.push(if name.is_empty() { "Other" } else { name });
    }
    let mut a = program("Universal Mach-O binary", "application/x-mach-binary");
    a.fact("Architectures", names.join(", "));
    Some(a)
}

fn java_class(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if head.get(3) != Some(&0xBE) {
        return None;
    }
    let (minor, major) = (u16be(head, 4)?, u16be(head, 6)?);
    if !(45..=200).contains(&major) {
        return None;
    }
    let mut a = program("Java class", "application/java-vm");
    if let Some((name, flags)) = java_name(&src.read_up_to(0, MAX_TABLE)) {
        a.fact("Class", name);
        a.fact(
            "Type",
            match flags {
                f if f & 0x8000 != 0 => "Module",
                f if f & 0x2000 != 0 => "Annotation",
                f if f & 0x4000 != 0 => "Enum",
                f if f & 0x0200 != 0 => "Interface",
                _ => "Class",
            },
        );
    }
    let release = match major {
        45..=48 => format!("1.{}", major - 44),
        _ => (major - 44).to_string(),
    };
    let preview = if major >= 56 && minor == 0xFFFF {
        ", with preview features"
    } else {
        ""
    };
    a.fact("Needs", format!("Java {release} or later{preview}"));
    a.fact("Class file version", major.to_string());
    Some(a)
}

/// The name and access flags of a class, which follow its constant pool.
fn java_name(b: &[u8]) -> Option<(String, u16)> {
    let count = usize::from(u16be(b, 8)?);
    let mut starts = vec![0usize; count];
    let (mut at, mut i) = (10usize, 1usize);
    while i < count {
        *starts.get_mut(i)? = at;
        let (size, slots) = match b.get(at)? {
            1 => (3 + usize::from(u16be(b, at + 1)?), 1),
            3 | 4 | 9..=12 | 17 | 18 => (5, 1),
            5 | 6 => (9, 2),
            7 | 8 | 16 | 19 | 20 => (3, 1),
            15 => (4, 1),
            _ => return None,
        };
        at += size;
        i += slots;
    }
    let class = *starts.get(usize::from(u16be(b, at + 2)?))?;
    if b.get(class) != Some(&7) {
        return None;
    }
    let name = *starts.get(usize::from(u16be(b, class + 1)?))?;
    if b.get(name) != Some(&1) {
        return None;
    }
    let len = usize::from(u16be(b, name + 1)?);
    let text = String::from_utf8_lossy(b.get(name + 3..name + 3 + len)?);
    Some((text.replace('/', "."), u16be(b, at)?))
}

/// An unsigned LEB128 number of up to 32 bits.
fn leb(b: &[u8], at: &mut usize) -> Option<u32> {
    let mut v = 0u64;
    for shift in 0..5 {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= u64::from(byte & 0x7F) << (shift * 7);
        if byte & 0x80 == 0 {
            return u32::try_from(v).ok();
        }
    }
    None
}

fn wasm(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let (version, layer) = (u16le(head, 4)?, u16le(head, 6)?);
    if layer == 1 {
        return Some(program("WebAssembly component", "application/wasm"));
    }
    if layer != 0 || version == 0 {
        return None;
    }
    let mut a = program("WebAssembly module", "application/wasm");
    let (mut functions, mut imports, mut exports) = (None, None, None);
    let (mut pos, mut sections) = (8u64, 0u32);
    for _ in 0..MAX_STEPS {
        // An identifier, a size, then usually the count of what is inside.
        let raw = src.read_up_to(pos, 16);
        let mut at = 1usize;
        let (Some(&kind), Some(size)) = (raw.first(), leb(&raw, &mut at)) else {
            break;
        };
        let body = at as u64;
        let count = leb(&raw, &mut at);
        match kind {
            2 => imports = count,
            3 => functions = count,
            7 => exports = count,
            _ => {}
        }
        sections += 1;
        pos = pos.saturating_add(body).saturating_add(size.into());
    }
    for (label, count) in [
        ("Functions", functions),
        ("Imports", imports),
        ("Exports", exports),
    ] {
        a.fact(label, count.map(|n| n.to_string()).unwrap_or_default());
    }
    if pos == src.len() && sections > 0 {
        a.fact("Sections", sections.to_string());
    }
    a.fact("Version", version.to_string());
    Some(a)
}

fn dex(head: &[u8]) -> Option<AssetInspection> {
    let version = head
        .get(4..7)
        .filter(|v| v.iter().all(u8::is_ascii_digit))?;
    if head.get(7) != Some(&0) {
        return None;
    }
    let mut a = program("Android DEX bytecode", "application/vnd.android.dex");
    // The tag is written in the file's own byte order, which is always this.
    if u32le(head, 40) == Some(0x1234_5678) {
        for (label, at) in [("Classes", 96), ("Methods", 88), ("Strings", 56)] {
            let count = u32le(head, at).map(|n| n.to_string());
            a.fact(label, count.unwrap_or_default());
        }
    }
    a.fact(
        "Format version",
        String::from_utf8_lossy(version).trim_start_matches('0'),
    );
    Some(a)
}

fn llvm_wrapper(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let inner = src.read_at(u32le(head, 8)?.into(), 4)?;
    if inner != b"BC\xC0\xDE" {
        return None;
    }
    let mut a = program("LLVM bitcode", "application/x-llvm-bitcode");
    a.fact("Architecture", cpu_name(u32le(head, 16)?, 0));
    Some(a)
}

/// Compiled Python opens with a number for the interpreter and `\r\n`, which
/// is too little without the extension. Only released versions are named.
fn python_bytecode(head: &[u8], ext: &str) -> Option<AssetInspection> {
    if !matches!(ext, "pyc" | "pyo") || head.get(2..4)? != b"\r\n" {
        return None;
    }
    let magic = u16le(head, 0)?;
    if !matches!(magic, 3000..=3999 | 62_000..=62_299) {
        return None;
    }
    let version = match magic {
        62_161 => "2.6",
        62_211 => "2.7",
        3310 => "3.4",
        3350 | 3351 => "3.5",
        3379 => "3.6",
        3394 => "3.7",
        3413 => "3.8",
        3425 => "3.9",
        3439 => "3.10",
        3495 => "3.11",
        3531 => "3.12",
        3571 => "3.13",
        3627 => "3.14",
        _ => "",
    };
    let mut a = program("Python bytecode", "application/x-python-code");
    a.fact("Python version", version);
    if (3390..=3999).contains(&magic) {
        // Since 3.7 a flag says whether the source is known by its date and
        // size or by its hash.
        match u32le(head, 4) {
            Some(0) => {
                if let Some(size) = u32le(head, 12) {
                    a.fact("Source size", format!("{size} bytes"));
                }
            }
            Some(1 | 3) => a.fact("Source check", "By hash"),
            _ => {}
        }
    }
    Some(a)
}

// --------------------------------------------------------- Documents

fn pdf(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = AssetInspection::new(AssetKind::Document, "PDF document", "application/pdf");
    let tail = src.read_up_to(src.len().saturating_sub(2048), 2048);
    let table = tail
        .windows(9)
        .rposition(|w| w == b"startxref")
        .and_then(|at| pdf_numbers(tail.get(at + 9..)?, 1)?.first().copied());
    let linear = pdf_linear_pages(src, head);
    let pages = linear.or_else(|| pdf_pages(src, table?));
    if let Some(pages) = pages {
        a.fact("Pages", pages.to_string());
    }
    if let Some([major, b'.', minor]) = head.get(5..8) {
        if major.is_ascii_digit() && minor.is_ascii_digit() {
            a.fact(
                "PDF version",
                format!("{}.{}", char::from(*major), char::from(*minor)),
            );
        }
    }
    // The trailer is a dictionary after the table, or the one that opens the
    // stream holding it.
    let encrypted = table.is_some_and(|at| {
        let trailer = match pdf_table(src, at) {
            Some(table) => table.trailer,
            None => {
                let raw = src.read_up_to(at, 2048);
                let end = find(&raw, b"stream").unwrap_or(raw.len());
                raw.get(..end).unwrap_or_default().to_vec()
            }
        };
        pdf_key(&trailer, b"/Encrypt").is_some()
    });
    if encrypted {
        a.fact("Encrypted", "Yes");
    }
    if linear.is_some() {
        a.fact("Fast web view", "Yes");
    }
    a
}

/// Up to `n` unsigned numbers separated by white space.
fn pdf_numbers(b: &[u8], n: usize) -> Option<Vec<u64>> {
    let out: Vec<u64> = b
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty())
        .take(n)
        .map_while(|w| {
            let digits = w.iter().take_while(|c| c.is_ascii_digit()).count();
            std::str::from_utf8(w.get(..digits)?).ok()?.parse().ok()
        })
        .collect();
    (out.len() == n).then_some(out)
}

/// What follows `key` in a dictionary, only when the key appears once: with
/// two it takes a real parser to know whose is whose.
fn pdf_key<'b>(b: &'b [u8], key: &[u8]) -> Option<&'b [u8]> {
    let mut found = None;
    let mut rest = b;
    while let Some(at) = find(rest, key) {
        rest = rest.get(at + key.len()..)?;
        if rest.first().is_some_and(u8::is_ascii_alphanumeric) {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(rest);
    }
    found
}

/// Pages stated by a linearized file, when nothing was appended to it since.
fn pdf_linear_pages(src: &Source, head: &[u8]) -> Option<u64> {
    let first = head.get(..1024).unwrap_or(head);
    let first = first.get(..find(first, b"endobj")?)?;
    pdf_key(first, b"/Linearized")?;
    let number = |key| pdf_numbers(pdf_key(first, key)?, 1)?.first().copied();
    (number(b"/L")? == src.len()).then(|| number(b"/N"))?
}

struct PdfTable {
    /// First object, how many, and where their 20-byte entries begin.
    parts: Vec<(u64, u64, u64)>,
    trailer: Vec<u8>,
}

fn pdf_table(src: &mut Source, pos: u64) -> Option<PdfTable> {
    let raw = src.read_up_to(pos, 64);
    let lead = raw.iter().take_while(|b| b.is_ascii_whitespace()).count();
    if !raw.get(lead..)?.starts_with(b"xref") {
        return None;
    }
    let mut at = pos.checked_add(lead as u64 + 4)?;
    let mut parts = Vec::new();
    for _ in 0..256 {
        let raw = src.read_up_to(at, 64);
        let lead = raw.iter().take_while(|b| b.is_ascii_whitespace()).count();
        let line = raw.get(lead..)?;
        if line.starts_with(b"trailer") {
            let raw = src.read_up_to(at.checked_add(lead as u64)?, 4096);
            let end = find(&raw, b"startxref").unwrap_or(raw.len());
            return Some(PdfTable {
                parts,
                trailer: raw.get(..end)?.to_vec(),
            });
        }
        let &[first, count] = pdf_numbers(line, 2)?.as_slice() else {
            return None;
        };
        // The entries begin after the line's end, which may be padded.
        let text = line.iter().position(|b| matches!(b, b'\r' | b'\n'))?;
        let gap = line.get(text..)?;
        let gap = gap.iter().take_while(|b| b.is_ascii_whitespace()).count();
        let entries = at.checked_add((lead + text + gap) as u64)?;
        parts.push((first, count, entries));
        at = entries.checked_add(count.checked_mul(20)?)?;
    }
    None
}

/// Pages from the root of the page tree, for files whose cross-reference is a
/// plain table. In the others the objects are compressed and this gives up.
fn pdf_pages(src: &mut Source, start: u64) -> Option<u64> {
    let mut tables = Vec::new();
    let mut next = Some(start);
    while let Some(at) = next {
        if tables.len() >= 16 {
            return None;
        }
        let table = pdf_table(src, at)?;
        next = pdf_key(&table.trailer, b"/Prev").and_then(|v| pdf_numbers(v, 1)?.first().copied());
        tables.push(table);
    }
    let reference = |b: &[u8], key: &[u8]| {
        let value = pdf_key(b, key)?;
        let numbers = pdf_numbers(value, 2)?;
        let mut words = value
            .split(|c| c.is_ascii_whitespace() || matches!(c, b'/' | b'>'))
            .filter(|w| !w.is_empty());
        (words.nth(2)? == b"R").then(|| numbers.first().copied())?
    };
    let mut object = |number: u64| {
        // The newest table comes first and overrides the older ones.
        let (first, _, entries) = tables
            .iter()
            .flat_map(|t| &t.parts)
            .find(|(first, n, _)| number >= *first && number - first < *n)?;
        let entry = src.read_at(entries.checked_add((number - first).checked_mul(20)?)?, 18)?;
        if entry.get(17) != Some(&b'n') {
            return None;
        }
        let raw = src.read_up_to(*pdf_numbers(&entry, 2)?.first()?, 64 * 1024);
        if pdf_numbers(&raw, 2)?.first() != Some(&number) {
            return None;
        }
        Some(raw.get(..find(&raw, b"endobj")?)?.to_vec())
    };
    let root = tables
        .first()
        .and_then(|t| reference(&t.trailer, b"/Root"))?;
    let catalog = object(root)?;
    // `/Type /Pages` never appears in a catalog, so the key is the tree.
    let tree = object(reference(&catalog, b"/Pages")?)?;
    pdf_key(&tree, b"/Kids")?;
    pdf_numbers(pdf_key(&tree, b"/Count")?, 1)?.first().copied()
}

/// The container of Office files before 2007, told apart by the streams at
/// its root; an embedded spreadsheet sits deeper and does not count.
fn ole(src: &mut Source, head: &[u8]) -> AssetInspection {
    let office = |format: &str, mime: &str| AssetInspection::new(AssetKind::Document, format, mime);
    let plain = data("OLE compound file", "application/x-ole-storage");
    let Some((installer, names)) = ole_root(src, head) else {
        return plain;
    };
    let has = |name: &str| names.iter().any(|n| n == name);
    if installer {
        program("Windows Installer package", "application/x-msi")
    } else if has("EncryptedPackage") {
        let mut a = office("Office document", "application/x-ole-storage");
        a.fact("Encrypted", "Yes");
        a
    } else if has("WordDocument") {
        office("Word 97-2003 document", "application/msword")
    } else if has("Workbook") {
        office("Excel 97-2003 workbook", "application/vnd.ms-excel")
    } else if has("Book") {
        office("Excel 5 workbook", "application/vnd.ms-excel")
    } else if has("PowerPoint Document") {
        office(
            "PowerPoint 97-2003 presentation",
            "application/vnd.ms-powerpoint",
        )
    } else if has("VisioDocument") {
        office("Visio 2003 drawing", "application/vnd.visio")
    } else if has("__properties_version1.0") {
        office("Outlook message", "application/vnd.ms-outlook")
    } else {
        plain
    }
}

/// Whether the root carries the Windows Installer class, and the names of the
/// streams directly under it.
fn ole_root(src: &mut Source, head: &[u8]) -> Option<(bool, Vec<String>)> {
    let shift = u16le(head, 30).filter(|s| matches!(s, 9 | 12))?;
    let size = 1usize << shift;
    let sector = |n: u32| (u64::from(n) + 1) << shift;
    let per_sector = size as u32 / 4;
    // The directory is a chain of sectors through the allocation table, whose
    // own first 109 sectors are listed in the header.
    let mut directory = Vec::new();
    let mut at = u32le(head, 48)?;
    for _ in 0..256 {
        if at >= 0xFFFF_FFFA {
            break;
        }
        let Some(raw) = src.read_at(sector(at), size) else {
            break;
        };
        directory.extend(raw);
        let index = (at / per_sector) as usize;
        let Some(fat) = (index < 109).then(|| u32le(head, 76 + index * 4)).flatten() else {
            break;
        };
        let slot = sector(fat) + u64::from(at % per_sector) * 4;
        let Some(next) = src.read_at(slot, 4).and_then(|b| u32le(&b, 0)) else {
            break;
        };
        at = next;
    }
    let entries = directory.as_chunks::<128>().0;
    let root = entries.first()?;
    const INSTALLER: [u8; 16] = [
        0x84, 0x10, 0x0C, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46,
    ];
    let installer = root.get(80..96) == Some(&INSTALLER);
    // Siblings form a binary tree; each entry is visited once.
    let mut names = Vec::new();
    let mut visited = vec![false; entries.len()];
    let mut stack = vec![u32le(root, 76)?];
    while let Some(index) = stack.pop() {
        let Some(entry) = entries.get(index as usize) else {
            continue;
        };
        if std::mem::replace(visited.get_mut(index as usize)?, true) {
            continue;
        }
        let len = usize::from(u16le(entry, 64)?).saturating_sub(2).min(62);
        names.push(utf16le(entry.get(..len)?));
        stack.extend([u32le(entry, 68)?, u32le(entry, 72)?]);
    }
    Some((installer, names))
}

fn utf16le(raw: &[u8]) -> String {
    let units = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

// -------------------------------------------------------------- Data

fn sqlite(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = data("SQLite database", "application/vnd.sqlite3");
    let page = match u16be(head, 16) {
        Some(1) => 65_536,
        Some(n) if n >= 512 && n.is_power_of_two() => u64::from(n),
        _ => return a,
    };
    let word = |at| u32be(head, at);
    // The stated count is only good when the last writer kept it up to date;
    // SQLite itself falls back to the file's size.
    let stated = word(28).filter(|n| *n > 0 && word(24) == word(92));
    let pages = stated
        .map(u64::from)
        .or_else(|| src.len().is_multiple_of(page).then_some(src.len() / page));
    if let Some(pages) = pages {
        a.fact("Pages", pages.to_string());
    }
    a.fact("Page size", format!("{page} bytes"));
    a.fact(
        "Text encoding",
        match word(56) {
            Some(1) => "UTF-8",
            Some(2) => "UTF-16 little-endian",
            Some(3) => "UTF-16 big-endian",
            _ => "",
        },
    );
    if let Some(version @ 1..) = word(60) {
        a.fact("User version", version.to_string());
    }
    if let Some(id @ 1..) = word(68) {
        let raw = id.to_be_bytes();
        // Most are four letters: `GPKG` is a GeoPackage.
        a.fact(
            "Application ID",
            if raw.iter().all(u8::is_ascii_graphic) {
                String::from_utf8_lossy(&raw).into_owned()
            } else {
                format!("0x{id:08X}")
            },
        );
    }
    if head.get(18) == Some(&2) {
        a.fact("Journal", "Write-ahead log");
    }
    if let Some(v @ 3_000_000..=3_999_999) = word(96) {
        a.fact(
            "Written by",
            format!("SQLite {}.{}.{}", v / 1_000_000, v / 1000 % 1000, v % 1000),
        );
    }
    a
}

fn sqlite_wal(src: &Source, head: &[u8]) -> Option<AssetInspection> {
    if u32be(head, 4)? != 3_007_000 {
        return None;
    }
    let mut a = data("SQLite write-ahead log", "application/octet-stream");
    if let Some(page) = u32be(head, 8).filter(|n| (512..=65_536).contains(n)) {
        a.fact("Page size", format!("{page} bytes"));
        // Space left from before the last checkpoint is part of this.
        let frames = src.len().saturating_sub(32) / (u64::from(page) + 24);
        a.fact("Frames", format!("up to {frames}"));
    }
    Some(a)
}

fn npy(src: &mut Source, head: &[u8]) -> AssetInspection {
    let mut a = data("NumPy array", "application/x-npy");
    let (len, at) = match head.get(6) {
        Some(1) => (u16le(head, 8).map(usize::from), 10),
        Some(2 | 3) => (u32le(head, 8).map(|n| n as usize), 12),
        _ => return a,
    };
    let Some(raw) = len.and_then(|n| src.read_at(at, n.min(64 * 1024))) else {
        return a;
    };
    let text = String::from_utf8_lossy(&raw);
    let after = |key: &str| Some(text.split_once(key)?.1.trim_start_matches([':', ' ']));
    // A record type is a list here instead of one quoted name.
    let descr = after("'descr'").unwrap_or_default();
    a.fact(
        "Data type",
        match descr.strip_prefix('\'').and_then(|d| d.split_once('\'')) {
            Some((name, _)) => npy_type(name),
            None if descr.starts_with('[') => "Structured".into(),
            None => String::new(),
        },
    );
    let shape = after("'shape'")
        .and_then(|s| s.strip_prefix('(')?.split_once(')'))
        .map(|(shape, _)| shape);
    if let Some(shape) = shape {
        let sides: Vec<&str> = shape
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if sides.is_empty() {
            a.fact("Shape", "Single value");
        } else if sides.iter().all(|s| s.bytes().all(|b| b.is_ascii_digit())) {
            a.fact("Shape", sides.join(" × "));
        }
    }
    if after("'fortran_order'").is_some_and(|v| v.starts_with("True")) {
        a.fact("Order", "Column first");
    }
    a
}

/// `<f4` as `float32`; anything unusual stays as written.
fn npy_type(descr: &str) -> String {
    let (order, rest) = match descr.split_at_checked(1) {
        Some(("<" | "|" | "=", rest)) => ("", rest),
        Some((">", rest)) => (" (big-endian)", rest),
        _ => ("", descr),
    };
    let name = match rest.split_at_checked(1) {
        Some(("b", "1")) => return "bool".into(),
        Some(("f", size)) => Some(("float", size)),
        Some(("i", size)) => Some(("int", size)),
        Some(("u", size)) => Some(("uint", size)),
        Some(("c", size)) => Some(("complex", size)),
        _ => None,
    };
    match name.and_then(|(name, size)| Some((name, size.parse::<u8>().ok()?))) {
        Some((name, bytes)) => format!("{name}{}{order}", u16::from(bytes) * 8),
        None => descr.to_string(),
    }
}

/// Just enough of Thrift's compact encoding to read a Parquet footer.
struct Thrift<'b> {
    b: &'b [u8],
    at: usize,
}

impl Thrift<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.b.get(self.at)?;
        self.at += 1;
        Some(b)
    }

    fn number(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in 0..10 {
            let b = self.byte()?;
            v |= u64::from(b & 0x7F).checked_shl(shift * 7)?;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn signed(&mut self) -> Option<i64> {
        let v = self.number()?;
        Some((v >> 1).cast_signed() ^ -(v & 1).cast_signed())
    }

    fn skip_bytes(&mut self, n: usize) -> Option<&[u8]> {
        let end = self.at.checked_add(n)?;
        let out = self.b.get(self.at..end)?;
        self.at = end;
        Some(out)
    }

    fn binary(&mut self) -> Option<&[u8]> {
        let len = usize::try_from(self.number()?).ok()?;
        self.skip_bytes(len)
    }

    /// The next field of a struct: its number and type, or type 0 at the end.
    fn field(&mut self, last: &mut u64) -> Option<(u64, u8)> {
        let b = self.byte()?;
        if b == 0 {
            return Some((0, 0));
        }
        *last = match b >> 4 {
            0 => u64::try_from(self.signed()?).ok()?,
            delta => last.checked_add(delta.into())?,
        };
        Some((*last, b & 15))
    }

    fn list(&mut self) -> Option<(u64, u8)> {
        let b = self.byte()?;
        let count = match b >> 4 {
            15 => self.number()?,
            n => n.into(),
        };
        Some((count, b & 15))
    }

    /// Skips a value. Every element of a list takes a byte at least, so a lie
    /// about the count ends with the buffer; nesting has its own limit.
    fn skip(&mut self, kind: u8, depth: u8) -> Option<()> {
        let depth = depth.checked_sub(1)?;
        match kind {
            1 | 2 => {}
            3 => {
                self.byte()?;
            }
            4..=6 => {
                self.number()?;
            }
            7 => {
                self.skip_bytes(8)?;
            }
            8 => {
                self.binary()?;
            }
            9 | 10 => {
                let (count, kind) = self.list()?;
                for _ in 0..count {
                    self.element(kind, depth)?;
                }
            }
            11 => {
                let count = self.number()?;
                if count > 0 {
                    let kinds = self.byte()?;
                    for _ in 0..count {
                        self.element(kinds >> 4, depth)?;
                        self.element(kinds & 15, depth)?;
                    }
                }
            }
            12 => {
                let mut last = 0;
                loop {
                    match self.field(&mut last)? {
                        (_, 0) => break,
                        (_, kind) => self.skip(kind, depth)?,
                    }
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// A flag in a list is a byte, where in a struct its type is its value.
    fn element(&mut self, kind: u8, depth: u8) -> Option<()> {
        self.skip(if kind <= 2 { 3 } else { kind }, depth)
    }
}

fn parquet(src: &mut Source) -> Option<AssetInspection> {
    let end = src.len().checked_sub(8).filter(|n| *n >= 4)?;
    let trailer = src.read_at(end, 8)?;
    if !trailer.ends_with(b"PAR1") {
        return None;
    }
    let mut a = data("Parquet table", "application/vnd.apache.parquet");
    let len = u32le(&trailer, 0)?;
    let footer = end
        .checked_sub(len.into())
        .and_then(|at| src.read_at(at, len as usize));
    if let Some(footer) = footer {
        parquet_facts(&footer, &mut a);
    }
    Some(a)
}

fn parquet_facts(footer: &[u8], a: &mut AssetInspection) -> Option<()> {
    let mut t = Thrift { b: footer, at: 0 };
    let mut last = 0;
    loop {
        match t.field(&mut last)? {
            (_, 0) => return Some(()),
            (2, 9) => {
                // The schema is a flattened tree; a node with no children is a
                // column.
                let (count, 12) = t.list()? else {
                    return None;
                };
                let mut columns = 0u64;
                for _ in 0..count {
                    let (mut last, mut leaf) = (0, true);
                    loop {
                        match t.field(&mut last)? {
                            (_, 0) => break,
                            (5, 5) => leaf = t.signed()? == 0,
                            (_, kind) => t.skip(kind, 16)?,
                        }
                    }
                    columns += u64::from(leaf);
                }
                a.fact("Columns", columns.to_string());
            }
            (3, 6) => {
                let rows = u64::try_from(t.signed()?).ok()?;
                a.fact("Rows", rows.to_string());
            }
            (4, 9) => {
                let (count, kind) = t.list()?;
                a.fact("Row groups", count.to_string());
                for _ in 0..count {
                    t.element(kind, 16)?;
                }
            }
            (6, 8) => {
                let writer = String::from_utf8_lossy(t.binary()?).into_owned();
                a.fact("Created by", writer);
            }
            (_, kind) => t.skip(kind, 16)?,
        }
    }
}

/// HDF5 may leave a block of 512 bytes to its user, as MATLAB does.
fn hdf5(head: &[u8]) -> Option<AssetInspection> {
    const MAGIC: &[u8] = b"\x89HDF\r\n\x1a\n";
    let matlab = head.starts_with(b"MATLAB 7.3 MAT-file");
    let start = [0, 512]
        .into_iter()
        .find(|at| head.get(*at..).is_some_and(|b| b.starts_with(MAGIC)))?;
    let mut a = if matlab {
        data("MATLAB data", "application/x-matlab-data")
    } else {
        data("HDF5 data", "application/x-hdf5")
    };
    if let Some(version @ 0..=3) = head.get(start + 8) {
        a.fact("Superblock version", version.to_string());
    }
    Some(a)
}

fn git_pack(head: &[u8]) -> Option<AssetInspection> {
    // Quake archives open with the same word; theirs is followed by an offset.
    let version = u32be(head, 4).filter(|v| matches!(v, 2 | 3))?;
    let mut a = data("Git pack", "application/x-git-packed-objects");
    if let Some(objects) = u32be(head, 8) {
        a.fact("Objects", objects.to_string());
    }
    a.fact("Version", version.to_string());
    Some(a)
}

fn git_pack_index(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if u32be(head, 4)? != 2 {
        return None;
    }
    let mut a = data("Git pack index", "application/x-git-packed-objects-toc");
    // The last of 256 running totals counts every object.
    let total = src.read_at(8 + 255 * 4, 4).and_then(|b| u32be(&b, 0));
    if let Some(objects) = total {
        a.fact("Objects", objects.to_string());
    }
    Some(a)
}

fn git_index(head: &[u8]) -> Option<AssetInspection> {
    let version = u32be(head, 4).filter(|v| (2..=4).contains(v))?;
    let mut a = data("Git index", "application/x-git-index");
    if let Some(files) = u32be(head, 8) {
        a.fact("Entries", files.to_string());
    }
    a.fact("Version", version.to_string());
    Some(a)
}

/// A Windows shortcut. Where it points and with which arguments is what
/// matters: a shortcut can start any program.
fn shortcut(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    const CLASS: &[u8] = &[1, 0x14, 2, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
    if head.get(4..20)? != CLASS {
        return None;
    }
    let mut a = data("Windows shortcut", "application/x-ms-shortcut");
    let raw = src.read_up_to(76, 256 * 1024);
    if let Some(flags) = u32le(head, 20) {
        shortcut_facts(&raw, flags, &mut a);
    }
    Some(a)
}

fn shortcut_facts(b: &[u8], flags: u32, a: &mut AssetInspection) -> Option<()> {
    let mut at = 0usize;
    if flags & 1 != 0 {
        at += 2 + usize::from(u16le(b, 0)?);
    }
    if flags & 2 != 0 {
        let size = u32le(b, at)? as usize;
        let info = b.get(at..at.checked_add(size)?)?;
        // Bit 0 says a local path is here; it is in the system's code page.
        if u32le(info, 8)? & 1 != 0 {
            let path = info.get(u32le(info, 16)? as usize..)?;
            a.fact("Target", c_text(path));
        }
        at += size;
    }
    for (bit, label) in [
        (4, "Description"),
        (8, "Relative path"),
        (0x10, "Working folder"),
        (0x20, "Arguments"),
        (0x40, "Icon"),
    ] {
        if flags & bit == 0 {
            continue;
        }
        let count = usize::from(u16le(b, at)?);
        let len = if flags & 0x80 != 0 { count * 2 } else { count };
        let raw = b.get(at + 2..at + 2 + len)?;
        a.fact(
            label,
            if flags & 0x80 != 0 {
                utf16le(raw)
            } else {
                c_text(raw)
            },
        );
        at += 2 + len;
    }
    Some(())
}

fn link_type(id: u32) -> String {
    match id {
        0 | 108 => "Loopback".into(),
        1 => "Ethernet".into(),
        9 => "PPP".into(),
        101 | 12 => "Raw IP".into(),
        105 => "Wi-Fi".into(),
        113 | 276 => "Linux cooked".into(),
        127 => "Wi-Fi with radio header".into(),
        187 | 201 => "Bluetooth".into(),
        189 | 220 => "USB".into(),
        n => format!("Type {n}"),
    }
}

fn pcap(head: &[u8], little: bool) -> Option<AssetInspection> {
    let (r16, r32, _) = readers(little);
    if r16(head, 4)? != 2 {
        return None;
    }
    let mut a = data("Packet capture", "application/vnd.tcpdump.pcap");
    if let Some(link) = r32(head, 20) {
        // The top bits tell of a checksum and are not part of the type.
        a.fact("Link type", link_type(link & 0xFFFF));
    }
    if let Some(limit @ 1..) = r32(head, 16) {
        a.fact("Packet size limit", format!("{limit} bytes"));
    }
    let fine = head.get(..4).is_some_and(|magic| magic.contains(&0x4D));
    a.fact("Times", if fine { "Nanoseconds" } else { "Microseconds" });
    Some(a)
}

fn pcapng(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let little = match head.get(8..12)? {
        [0x4D, 0x3C, 0x2B, 0x1A] => true,
        [0x1A, 0x2B, 0x3C, 0x4D] => false,
        _ => return None,
    };
    let (r16, r32, _) = readers(little);
    let mut a = data("Packet capture (pcapng)", "application/x-pcapng");
    // The first interface normally follows the section header.
    let next = src.read_up_to(r32(head, 4)?.into(), 12);
    if r32(&next, 0) == Some(1) {
        if let Some(link) = r16(&next, 8) {
            a.fact("Link type", link_type(link.into()));
        }
    }
    if let (Some(major), Some(minor)) = (r16(head, 12), r16(head, 14)) {
        a.fact("Format version", format!("{major}.{minor}"));
    }
    Some(a)
}

fn plist(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if !head.get(6..8)?.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut a = data("Binary property list", "application/x-bplist");
    if let Some((kind, objects)) = plist_top(src) {
        a.fact("Contents", kind);
        a.fact("Objects", objects.to_string());
    }
    Some(a)
}

/// What the outermost value is, found through the trailer.
fn plist_top(src: &mut Source) -> Option<(String, u64)> {
    let trailer = src.read_at(src.len().checked_sub(32)?, 32)?;
    let width = usize::from(*trailer.get(6)?);
    let (objects, top, table) = (
        u64be(&trailer, 8)?,
        u64be(&trailer, 16)?,
        u64be(&trailer, 24)?,
    );
    if !(1..=8).contains(&width) || top >= objects || table >= src.len() {
        return None;
    }
    let slot = table.checked_add(top.checked_mul(width as u64)?)?;
    let offset = src.read_at(slot, width)?;
    let offset = offset.iter().fold(0u64, |v, b| v << 8 | u64::from(*b));
    let object = src.read_up_to(offset, 10);
    let marker = *object.first()?;
    let count = match marker & 15 {
        // A longer count follows as a number object of its own.
        15 => {
            let len = 1usize.checked_shl((object.get(1)? & 15).into())?;
            let raw = object.get(2..2usize.checked_add(len)?)?;
            raw.iter().fold(0u64, |v, b| v << 8 | u64::from(*b))
        }
        n => n.into(),
    };
    let (name, unit) = match marker >> 4 {
        13 => ("Dictionary", if count == 1 { "key" } else { "keys" }),
        10 => ("Array", if count == 1 { "item" } else { "items" }),
        _ => return Some(("Single value".into(), objects)),
    };
    Some((format!("{name}, {count} {unit}"), objects))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn run(bytes: &[u8], ext: &str) -> Option<AssetInspection> {
        let mut file = Cursor::new(bytes.to_vec());
        inspect(&mut Source::new(&mut file).unwrap(), ext)
    }

    fn seen(bytes: &[u8], ext: &str) -> String {
        let a = run(bytes, ext).expect("recognised");
        let mut out = a.format;
        for f in a.facts {
            out.push_str(&format!("|{}={}", f.label, f.value));
        }
        out
    }

    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    /// Writes values over a zeroed buffer at the offsets given.
    fn layout(len: usize, parts: &[(usize, &[u8])]) -> Vec<u8> {
        let mut out = vec![0; len];
        for (at, bytes) in parts {
            out[*at..at + bytes.len()].copy_from_slice(bytes);
        }
        out
    }

    fn elf_file(kind: u8) -> Vec<u8> {
        layout(
            512,
            &[
                (0, b"\x7FELF\x02\x01\x01"),
                (16, &[kind, 0, 183, 0]),
                (32, &64u64.to_le_bytes()),
                (40, &256u64.to_le_bytes()),
                (54, &[56, 0, 2, 0, 64, 0, 3, 0, 1, 0]),
                // PT_INTERP and PT_DYNAMIC.
                (64, &3u32.to_le_bytes()),
                (72, &200u64.to_le_bytes()),
                (96, &12u64.to_le_bytes()),
                (120, &2u32.to_le_bytes()),
                (200, b"/lib/ld.so.1"),
                (220, b"\0.debug_info\0"),
                // Section 1 holds the names, section 2 the symbols.
                (256 + 64 + 24, &220u64.to_le_bytes()),
                (256 + 64 + 32, &13u64.to_le_bytes()),
                (256 + 128 + 4, &2u32.to_le_bytes()),
            ],
        )
    }

    fn pe_file(flags: u16, subsystem: u8) -> Vec<u8> {
        layout(
            400,
            &[
                (0, b"MZ"),
                (0x3C, &128u32.to_le_bytes()),
                (128, b"PE\0\0"),
                (132, &0x8664u16.to_le_bytes()),
                (134, &[5, 0]),
                (150, &flags.to_le_bytes()),
                (152, &0x20Bu16.to_le_bytes()),
                (152 + 68, &[subsystem, 0]),
                (152 + 108, &16u32.to_le_bytes()),
                (152 + 112 + 4 * 8 + 4, &[1]),
                (152 + 112 + 14 * 8 + 4, &[72]),
            ],
        )
    }

    fn mach_file() -> Vec<u8> {
        cat(&[
            &[0xCF, 0xFA, 0xED, 0xFE],
            &0x0100_000Cu32.to_le_bytes(),
            &[0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 40, 0, 0, 0],
            &[0; 8],
            &[0x32, 0, 0, 0, 24, 0, 0, 0, 1, 0, 0, 0, 0, 3, 13, 0],
            &[0; 8],
            &[0x1D, 0, 0, 0, 16, 0, 0, 0],
            &[0; 8],
        ])
    }

    fn universal_file() -> Vec<u8> {
        let slice = |cpu: u32, offset: u32| {
            cat(&[
                &cpu.to_be_bytes(),
                &[0; 4],
                &offset.to_be_bytes(),
                &10u32.to_be_bytes(),
                &[0; 4],
            ])
        };
        cat(&[
            &[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 2],
            &slice(0x0100_0007, 48),
            &slice(0x0100_000C, 58),
            &[0; 20],
        ])
    }

    fn class_file() -> Vec<u8> {
        cat(&[
            &[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61, 0, 5],
            &[5, 0, 0, 0, 0, 0, 0, 0, 1], // a long, which takes two slots
            &[1, 0, 9],
            b"dev/Probe",
            &[7, 0, 3],
            &[0x06, 0, 0, 4],
        ])
    }

    fn wasm_file() -> Vec<u8> {
        cat(&[
            b"\0asm\x01\0\0\0",
            &[2, 3, 4, 0, 0],
            &[3, 0x82, 0x00, 7, 0],
            &[7, 1, 2],
        ])
    }

    fn pdf_file() -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for body in [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R /PageMode /UseNone >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 42 >>\nendobj\n",
        ] {
            offsets.push(out.len());
            out.extend(body.as_bytes());
        }
        let start = out.len();
        out.extend(b"xref\n0 3\n0000000000 65535 f \n");
        for at in offsets {
            out.extend(format!("{at:010} 00000 n \n").as_bytes());
        }
        out.extend(
            format!("trailer\n<< /Size 3 /Root 1 0 R /Encrypt 9 0 R >>\nstartxref\n{start}\n%%EOF")
                .as_bytes(),
        );
        out
    }

    fn ole_file(stream: &str, installer: bool) -> Vec<u8> {
        let name: Vec<u8> = stream.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let class: &[u8] = if installer {
            &[
                0x84, 0x10, 0x0C, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46,
            ]
        } else {
            &[]
        };
        layout(
            512 * 3,
            &[
                (0, b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"),
                (30, &[9, 0]),
                (48, &1u32.to_le_bytes()),
                (76, &0u32.to_le_bytes()),
                // Sector 0 is the allocation table, sector 1 the directory.
                (512 + 4, &0xFFFF_FFFEu32.to_le_bytes()),
                (1024 + 76, &1u32.to_le_bytes()),
                (1024 + 80, class),
                (1152, &name),
                (1152 + 64, &[name.len() as u8 + 2, 0]),
                (1152 + 68, &[0xFF; 8]),
                // Not under the root, so it must not decide.
                (1280, b"W\0o\0r\0k\0b\0o\0o\0k\0"),
                (1280 + 64, &[18, 0]),
            ],
        )
    }

    fn sqlite_file() -> Vec<u8> {
        layout(
            1024,
            &[
                (0, b"SQLite format 3\0\x02\0\x02\x02"),
                (24, &[0, 0, 0, 9]),
                (28, &[0, 0, 0, 2]),
                (56, &[0, 0, 0, 1, 0, 0, 0, 7]),
                (68, b"GPKG"),
                (92, &[0, 0, 0, 9]),
                (96, &3_045_001u32.to_be_bytes()),
            ],
        )
    }

    fn npy_file() -> Vec<u8> {
        let header = "{'descr': '<f4', 'fortran_order': True, 'shape': (3, 224, 224), }\n";
        cat(&[
            b"\x93NUMPY\x01\0",
            &(header.len() as u16).to_le_bytes(),
            header.as_bytes(),
            &[0; 8],
        ])
    }

    fn parquet_file() -> Vec<u8> {
        let footer = cat(&[
            &[0x15, 4],
            // Three schema nodes: a root with two children, then two columns.
            &[0x19, 0x3C],
            &[0x48, 1, b'r', 0x15, 4, 0],
            &[0x15, 2, 0x38, 1, b'a', 0],
            &[0x15, 2, 0x38, 1, b'b', 0],
            &[0x16, 0xD0, 0x0F],
            // One row group: a list of flags, a map, then a double.
            &[
                0x19, 0x1C, 0x19, 0x21, 1, 2, 0x1B, 1, 0x85, 1, b'k', 6, 0x17,
            ],
            &[0; 8],
            &[0],
            &[0x28, 5],
            b"probe",
            &[0],
        ]);
        cat(&[
            b"PAR1",
            &footer,
            &(footer.len() as u32).to_le_bytes(),
            b"PAR1",
        ])
    }

    fn lnk_file() -> Vec<u8> {
        let wide = |s: &str| -> Vec<u8> {
            let raw: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
            cat(&[&(s.encode_utf16().count() as u16).to_le_bytes(), &raw])
        };
        let path = b"C:\\Tools\\run.exe\0";
        let info = cat(&[
            &(28 + path.len() as u32).to_le_bytes(),
            &28u32.to_le_bytes(),
            &1u32.to_le_bytes(),
            &[0; 4],
            &28u32.to_le_bytes(),
            &[0; 8],
            path,
        ]);
        let mut out = layout(
            76,
            &[
                (0, &[0x4C]),
                (
                    4,
                    &[1, 0x14, 2, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46],
                ),
                (20, &(1u32 | 2 | 0x20 | 0x80).to_le_bytes()),
            ],
        );
        out.extend(cat(&[&[2, 0, 0, 0], &info, &wide("--hidden")]));
        out
    }

    fn plist_file() -> Vec<u8> {
        cat(&[
            b"bplist00",
            &[0xD1, 1, 2],
            &[0x51, b'k', 0x51, b'v'],
            &[8, 11, 13],
            &[0; 6],
            &[1, 1],
            &3u64.to_be_bytes(),
            &0u64.to_be_bytes(),
            &15u64.to_be_bytes(),
        ])
    }

    fn wal_file() -> Vec<u8> {
        cat(&[
            &[0x37, 0x7F, 0x06, 0x82],
            &3_007_000u32.to_be_bytes(),
            &512u32.to_be_bytes(),
            &[0; 20],
            &[0; 536 * 3],
        ])
    }

    fn pcap_file() -> Vec<u8> {
        cat(&[
            &[0xD4, 0xC3, 0xB2, 0xA1, 2, 0, 4, 0],
            &[0; 8],
            &65_535u32.to_le_bytes(),
            &1u32.to_le_bytes(),
        ])
    }

    fn pcapng_file() -> Vec<u8> {
        cat(&[
            &[
                0x0A, 0x0D, 0x0D, 0x0A, 28, 0, 0, 0, 0x4D, 0x3C, 0x2B, 0x1A, 1, 0, 0, 0,
            ],
            &[0xFF; 8],
            &28u32.to_le_bytes(),
            &[1, 0, 0, 0, 20, 0, 0, 0, 113, 0, 0, 0],
        ])
    }

    fn dex_file() -> Vec<u8> {
        layout(
            112,
            &[
                (0, b"dex\n039\0"),
                (40, &0x1234_5678u32.to_le_bytes()),
                (56, &[30]),
                (88, &[20]),
                (96, &[10]),
            ],
        )
    }

    #[test]
    fn native_programs() {
        assert_eq!(
            seen(&elf_file(3), ""),
            "ELF executable|Architecture=ARM64, 64-bit|Linking=Dynamic|Interpreter=/lib/ld.so.1|Symbols=Included|Debug info=Included"
        );
        assert!(seen(&elf_file(1), "").starts_with("ELF object file|"));
        assert_eq!(
            seen(&pe_file(0x22, 3), ""),
            "Windows executable|Architecture=x86-64|Subsystem=Windows console|.NET=Yes|Signature=Present, not checked|Sections=5"
        );
        assert!(seen(&pe_file(0x2022, 2), "").starts_with("Windows library|"));
        assert!(seen(&pe_file(0x22, 10), "").starts_with("UEFI program|"));
        assert_eq!(
            seen(&mach_file(), ""),
            "Mach-O executable|Architecture=ARM64|Minimum system=macOS 13.3|Signature=Present, not checked"
        );
        assert_eq!(
            seen(&universal_file(), ""),
            "Universal Mach-O binary|Architectures=x86-64, ARM64"
        );
    }

    #[test]
    fn a_dos_program_needs_more_than_two_letters() {
        let file = layout(
            600,
            &[
                (0, b"MZ"),
                (2, &[88, 0, 2, 0]),
                (8, &[2, 0]),
                (0x18, &[0x1C]),
            ],
        );
        assert_eq!(seen(&file, "exe"), "DOS executable");
        assert!(run(&file, "dat").is_none());
        // A Windows program cut before its header is not a DOS one.
        assert!(run(&pe_file(0x22, 3)[..100], "exe").is_none());
    }

    #[test]
    fn bytecode() {
        assert_eq!(
            seen(&class_file(), ""),
            "Java class|Class=dev.Probe|Type=Interface|Needs=Java 17 or later|Class file version=61"
        );
        assert_eq!(
            seen(&wasm_file(), ""),
            "WebAssembly module|Functions=7|Imports=4|Exports=2|Sections=3|Version=1"
        );
        assert_eq!(seen(b"\0asm\x0D\0\x01\0", ""), "WebAssembly component");
        assert_eq!(
            seen(&dex_file(), ""),
            "Android DEX bytecode|Classes=10|Methods=20|Strings=30|Format version=39"
        );
        let pyc = cat(&[
            &3531u16.to_le_bytes(),
            b"\r\n",
            &[0; 8],
            &[44, 1, 0, 0, 0xE3],
        ]);
        assert_eq!(
            seen(&pyc, "pyc"),
            "Python bytecode|Python version=3.12|Source size=300 bytes"
        );
        assert!(run(&pyc, "bin").is_none());
        assert_eq!(seen(b"BC\xC0\xDE\x35\x14", ""), "LLVM bitcode");
    }

    #[test]
    fn pdf_pages_only_when_they_can_be_followed() {
        let file = pdf_file();
        assert_eq!(
            seen(&file, "pdf"),
            "PDF document|Pages=42|PDF version=1.4|Encrypted=Yes"
        );
        let cut = &file[..file.len() - 80];
        assert_eq!(seen(cut, "pdf"), "PDF document|PDF version=1.4");

        let mut linear = b"%PDF-1.6\n1 0 obj\n<< /Linearized 1 /L 0300 /N 7 >>\nendobj\n".to_vec();
        linear.resize(300, b' ');
        assert_eq!(
            seen(&linear, ""),
            "PDF document|Pages=7|PDF version=1.6|Fast web view=Yes"
        );
        linear.push(b' ');
        assert_eq!(seen(&linear, ""), "PDF document|PDF version=1.6");
    }

    #[test]
    fn office_files_are_told_by_their_root_streams() {
        assert_eq!(
            seen(&ole_file("WordDocument", false), "xls"),
            "Word 97-2003 document"
        );
        assert_eq!(
            seen(&ole_file("PowerPoint Document", false), ""),
            "PowerPoint 97-2003 presentation"
        );
        assert_eq!(seen(&ole_file("Other", false), "doc"), "OLE compound file");
        assert_eq!(
            seen(&ole_file("Other", true), ""),
            "Windows Installer package"
        );
    }

    #[test]
    fn databases_and_arrays() {
        assert_eq!(
            seen(&sqlite_file(), ""),
            "SQLite database|Pages=2|Page size=512 bytes|Text encoding=UTF-8|User version=7|Application ID=GPKG|Journal=Write-ahead log|Written by=SQLite 3.45.1"
        );
        assert_eq!(
            seen(&wal_file(), ""),
            "SQLite write-ahead log|Page size=512 bytes|Frames=up to 3"
        );
        assert_eq!(
            seen(&npy_file(), ""),
            "NumPy array|Data type=float32|Shape=3 × 224 × 224|Order=Column first"
        );
        assert_eq!(npy_type(">i2"), "int16 (big-endian)");
        assert_eq!(npy_type("<M8[ns]"), "<M8[ns]");
        assert_eq!(
            seen(&parquet_file(), ""),
            "Parquet table|Columns=2|Rows=1000|Row groups=1|Created by=probe"
        );
        assert_eq!(
            seen(b"\x89HDF\r\n\x1a\n\x02", ""),
            "HDF5 data|Superblock version=2"
        );
    }

    #[test]
    fn system_files() {
        assert_eq!(
            seen(b"PACK\0\0\0\x02\0\0\x01\0", ""),
            "Git pack|Objects=256|Version=2"
        );
        assert_eq!(
            seen(b"DIRC\0\0\0\x02\0\0\0\x05", ""),
            "Git index|Entries=5|Version=2"
        );
        let index = layout(1100, &[(0, b"\xFFtOc\0\0\0\x02"), (1028, &[0, 0, 0, 9])]);
        assert_eq!(seen(&index, ""), "Git pack index|Objects=9");
        assert_eq!(seen(b"\0\0\0\x01Bud1\0", ""), "macOS folder settings");
        assert_eq!(
            seen(&lnk_file(), ""),
            "Windows shortcut|Target=C:\\Tools\\run.exe|Arguments=--hidden"
        );
        assert_eq!(
            seen(&plist_file(), ""),
            "Binary property list|Contents=Dictionary, 1 key|Objects=3"
        );
        assert_eq!(
            seen(&pcap_file(), ""),
            "Packet capture|Link type=Ethernet|Packet size limit=65535 bytes|Times=Microseconds"
        );
        assert_eq!(
            seen(&pcapng_file(), ""),
            "Packet capture (pcapng)|Link type=Linux cooked|Format version=1.0"
        );
    }

    #[test]
    fn unrelated_bytes_are_not_claimed() {
        for (bytes, ext) in [
            (&b""[..], "exe"),
            (&[0; 4096], "pyc"),
            (b"PACK\x0C\0\0\0\x40\0\0\0", "pak"),
            (
                b"MZ and then some words, no program here at all, just a long enough line",
                "exe",
            ),
            (b"PAR1 without an end", "parquet"),
            (b"\xCA\xFE\xBA\xBE\0\0\0\x03", "bin"),
        ] {
            assert!(run(bytes, ext).is_none(), "{ext}");
        }
    }

    #[test]
    fn damage_never_panics() {
        let files = [
            elf_file(3),
            pe_file(0x22, 3),
            mach_file(),
            universal_file(),
            class_file(),
            wasm_file(),
            dex_file(),
            pdf_file(),
            ole_file("Workbook", false),
            sqlite_file(),
            wal_file(),
            npy_file(),
            parquet_file(),
            lnk_file(),
            plist_file(),
            pcap_file(),
            pcapng_file(),
        ];
        let mut seed = 0x9E37_79B9u32;
        for file in files {
            for n in 0..file.len() {
                run(&file[..n], "exe");
            }
            for _ in 0..600 {
                let mut bad = file.clone();
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (seed >> 8) as usize % bad.len();
                bad[at] = match seed % 4 {
                    0 => 0xFF,
                    1 => 0,
                    _ => (seed >> 24) as u8,
                };
                run(&bad, "exe");
            }
        }
    }
}
