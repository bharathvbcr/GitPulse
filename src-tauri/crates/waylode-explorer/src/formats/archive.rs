// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Archive listings. Nothing is extracted: only names, sizes and kinds leave
//! this module.

use super::{clip, zip, ArchiveEntry, ArchivePreview};
use std::io::Read;

const MAX_ENTRIES: usize = 5_000;
const MAX_PATH_CHARS: usize = 1_024;
/// Bytes a `.tar.gz` may inflate to while it is being listed. They are counted
/// and dropped, so this bounds time; past it the listing says it is partial.
const MAX_INFLATED_BYTES: u64 = 256 * 1024 * 1024;
/// Largest long-name or extended-header record that is held in memory.
const MAX_TAR_META_BYTES: u64 = 64 * 1024;
const BLOCK: usize = 512;

fn entry(mut path: String, size: u64, is_dir: bool) -> ArchiveEntry {
    let unsafe_path = is_unsafe(&path);
    clip(&mut path, MAX_PATH_CHARS);
    ArchiveEntry {
        path,
        size,
        is_dir,
        unsafe_path,
    }
}

/// A name that could land outside the folder an unpacker was pointed at, read
/// the way any of the three platforms would.
fn is_unsafe(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    drive || path.starts_with(['/', '\\']) || path.contains('\0') || {
        path.split(['/', '\\']).any(|part| part == "..")
    }
}

pub(super) fn list_zip(bytes: &[u8]) -> Result<ArchivePreview, String> {
    let directory = zip::read_directory(bytes, MAX_ENTRIES)?;
    let truncated = directory.total > directory.entries.len();
    Ok(ArchivePreview {
        format: "zip".into(),
        entries: directory
            .entries
            .into_iter()
            .map(|found| {
                let is_dir = found.name.ends_with('/');
                entry(found.name, found.size, is_dir)
            })
            .collect(),
        total_entries: directory.total,
        truncated,
    })
}

pub(super) fn list_tar(bytes: &[u8]) -> Result<ArchivePreview, String> {
    walk_tar(bytes, u64::MAX, "tar")
}

pub(super) fn list_tar_gz(bytes: &[u8]) -> Result<ArchivePreview, String> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Err("The file is not a gzip archive.".into());
    }
    walk_tar(
        flate2::read::MultiGzDecoder::new(bytes),
        MAX_INFLATED_BYTES,
        "tar.gz",
    )
}

/// Reads as much of `block` as the stream still has.
fn fill(source: &mut impl Read, block: &mut [u8]) -> Result<usize, String> {
    let mut got = 0;
    while got < block.len() {
        match source.read(&mut block[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err("The compressed data is damaged.".into()),
        }
    }
    Ok(got)
}

fn walk_tar(source: impl Read, budget: u64, format: &str) -> Result<ArchivePreview, String> {
    let mut source = source.take(budget);
    let mut preview = ArchivePreview {
        format: format.into(),
        entries: Vec::new(),
        total_entries: 0,
        truncated: false,
    };
    let mut long_name: Option<String> = None;
    let mut long_size: Option<u64> = None;
    let mut block = [0u8; BLOCK];
    loop {
        let got = fill(&mut source, &mut block)?;
        // A name or size read ahead belongs to an entry that has to follow.
        let owed = long_name.is_some() || long_size.is_some();
        if got == 0 && source.limit() > 0 && preview.total_entries > 0 && !owed {
            break; // some writers leave out the closing zero blocks
        }
        if got < BLOCK {
            if source.limit() == 0 {
                preview.truncated = true;
                break;
            }
            return Err(if preview.total_entries == 0 {
                "The file is not a tar archive.".into()
            } else {
                "The archive ends in the middle of an entry.".to_string()
            });
        }
        if block.iter().all(|&byte| byte == 0) {
            break;
        }
        if !checksum_matches(&block) {
            return Err(if preview.total_entries == 0 {
                "The file is not a tar archive.".into()
            } else {
                "The archive is damaged after the first entries.".to_string()
            });
        }
        let kind = block[156];
        let declared = number(&block[124..136]).ok_or("The archive has an unreadable size.")?;
        match kind {
            // GNU long name, POSIX extended header: both describe the next entry.
            b'L' | b'x' => {
                if declared > MAX_TAR_META_BYTES {
                    return Err("The archive has an oversized name record.".into());
                }
                let mut body = Vec::new();
                (&mut source)
                    .take(declared)
                    .read_to_end(&mut body)
                    .map_err(|_| "The compressed data is damaged.")?;
                if (body.len() as u64) < declared && source.limit() > 0 {
                    return Err("The archive ends in the middle of an entry.".into());
                }
                skip(&mut source, padding(declared))?;
                if kind == b'L' {
                    long_name = Some(text(&body));
                } else {
                    let (path, size) = extended(&body);
                    long_name = path.or(long_name);
                    long_size = size.or(long_size);
                }
                continue;
            }
            // GNU long link target and global headers: nothing listed uses them.
            b'K' | b'g' => {
                skip(&mut source, declared)?;
                skip(&mut source, padding(declared))?;
                continue;
            }
            _ => {}
        }
        // Links, devices and folders carry no content whatever they declare.
        let stored = match kind {
            b'1'..=b'6' => 0,
            _ => long_size.unwrap_or(declared),
        };
        long_size = None;
        let mut size = stored;
        if kind == b'S' {
            // GNU's sparse file: the header holds its real size, and a map too
            // long for the header goes on in blocks before the content.
            size = number(&block[483..495]).ok_or("The archive has an unreadable size.")?;
            let mut more = block[482] != 0;
            while more {
                let mut map = [0u8; BLOCK];
                if fill(&mut source, &mut map)? < BLOCK {
                    if source.limit() > 0 {
                        return Err("The archive ends in the middle of an entry.".into());
                    }
                    break;
                }
                more = map[504] != 0;
            }
        }
        let path = long_name.take().unwrap_or_else(|| header_name(&block));
        let is_dir = kind == b'5' || path.ends_with('/');
        preview.total_entries += 1;
        if preview.entries.len() < MAX_ENTRIES {
            preview.entries.push(entry(path, size, is_dir));
        } else {
            preview.truncated = true;
        }
        // An entry whose content stops short is a cut archive, unless it is the
        // budget that stopped it: the next header read reports that.
        if skip(&mut source, stored)? < stored && source.limit() > 0 {
            return Err("The archive ends in the middle of an entry.".into());
        }
        skip(&mut source, padding(stored))?;
    }
    Ok(preview)
}

fn padding(size: u64) -> u64 {
    let block = BLOCK as u64;
    (block - size % block) % block
}

/// Discards content without holding it and returns how much there was.
fn skip(source: &mut impl Read, count: u64) -> Result<u64, String> {
    std::io::copy(&mut source.take(count), &mut std::io::sink())
        .map_err(|_| "The compressed data is damaged.".into())
}

fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn header_name(block: &[u8; BLOCK]) -> String {
    let name = text(&block[..100]);
    // Only POSIX headers have a prefix; GNU keeps other data in those bytes.
    let prefix = if &block[257..263] == b"ustar\0" {
        text(&block[345..500])
    } else {
        String::new()
    };
    if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    }
}

/// An octal field, or GNU's base-256 form for sizes octal cannot hold.
fn number(field: &[u8]) -> Option<u64> {
    if field[0] == 0x80 {
        return field[1..]
            .iter()
            .try_fold(0u64, |sum, &b| sum.checked_mul(256)?.checked_add(b.into()));
    }
    let digits = std::str::from_utf8(field).ok()?;
    let digits = digits.trim_matches(|c| c == '\0' || c == ' ');
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    u64::from_str_radix(digits, 8).ok()
}

fn checksum_matches(block: &[u8; BLOCK]) -> bool {
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(at, &b)| u64::from(if (148..156).contains(&at) { b' ' } else { b }))
        .sum();
    number(&block[148..156]) == Some(sum)
}

/// `path` and `size` from POSIX extended records (`"<length> key=value\n"`).
fn extended(mut body: &[u8]) -> (Option<String>, Option<u64>) {
    let (mut path, mut size) = (None, None);
    while let Some(space) = body.iter().position(|&b| b == b' ') {
        let length = std::str::from_utf8(&body[..space])
            .ok()
            .and_then(|digits| digits.parse::<usize>().ok());
        let Some(record) = length.and_then(|length| body.get(space + 1..length)) else {
            break;
        };
        let record = record.strip_suffix(b"\n").unwrap_or(record);
        if let Some(value) = record.strip_prefix(b"path=") {
            path = Some(text(value));
        } else if let Some(value) = record.strip_prefix(b"size=") {
            size = text(value).parse().ok();
        }
        // `space + 1..length` was in bounds, so this always moves forward.
        body = &body[length.unwrap_or(body.len())..];
    }
    (path, size)
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::testzip;
    use super::*;
    use std::io::Write;

    fn header(name: &[u8], size: u64, kind: u8) -> [u8; BLOCK] {
        let mut block = [0u8; BLOCK];
        block[..name.len()].copy_from_slice(name);
        block[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        block[156] = kind;
        block[257..263].copy_from_slice(b"ustar\0");
        seal(&mut block);
        block
    }

    fn seal(block: &mut [u8; BLOCK]) {
        block[148..156].fill(b' ');
        let sum: u64 = block.iter().map(|&b| u64::from(b)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    fn push(out: &mut Vec<u8>, header: &[u8; BLOCK], content: &[u8]) {
        out.extend(header);
        out.extend(content);
        out.extend(vec![0; padding(content.len() as u64) as usize]);
    }

    pub(in crate::formats) fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, content) in files {
            let kind = if name.ends_with('/') { b'5' } else { b'0' };
            push(
                &mut out,
                &header(name.as_bytes(), content.len() as u64, kind),
                content,
            );
        }
        out.extend([0; BLOCK * 2]);
        out
    }

    pub(in crate::formats) fn gz(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn lists_a_zip_and_flags_names_that_would_escape() {
        let zip = testzip::build(&[
            ("docs/", b""),
            ("docs/a.txt", b"hello"),
            ("../../etc/passwd", b"x"),
            ("/abs", b""),
            ("C:\\win", b""),
            ("ok..name", b""),
        ]);
        let list = list_zip(&zip).unwrap();
        assert_eq!(list.format, "zip");
        assert!(list.entries[0].is_dir);
        assert_eq!(list.entries[1].size, 5);
        let flagged: Vec<bool> = list.entries.iter().map(|e| e.unsafe_path).collect();
        assert_eq!(flagged, [false, false, true, true, true, false]);
        assert_eq!((list.total_entries, list.truncated), (6, false));
    }

    #[test]
    fn a_zip_past_the_entry_limit_reports_the_true_count() {
        let names: Vec<String> = (0..MAX_ENTRIES + 3).map(|i| format!("f{i}")).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
        let list = list_zip(&testzip::build_with(&files, false)).unwrap();
        assert_eq!(list.entries.len(), MAX_ENTRIES);
        assert_eq!(list.total_entries, MAX_ENTRIES + 3);
        assert!(list.truncated);
    }

    #[test]
    fn lists_tar_and_tar_gz_the_same() {
        let plain = tar(&[("d/", b""), ("d/a.txt", &[7; 700]), ("../up", b"x")]);
        let list = list_tar(&plain).unwrap();
        assert_eq!(list.format, "tar");
        assert_eq!(list.total_entries, 3);
        assert!(list.entries[0].is_dir);
        assert_eq!(
            (list.entries[1].path.as_str(), list.entries[1].size),
            ("d/a.txt", 700)
        );
        assert!(list.entries[2].unsafe_path);
        let packed = list_tar_gz(&gz(&plain)).unwrap();
        assert_eq!(packed.format, "tar.gz");
        assert_eq!(packed.entries, list.entries);
    }

    #[test]
    fn long_names_come_from_gnu_and_posix_records() {
        let long = "x/".repeat(90) + "end";
        let mut out = Vec::new();
        push(
            &mut out,
            &header(b"@LongLink", long.len() as u64, b'L'),
            long.as_bytes(),
        );
        push(&mut out, &header(b"cut", 3, b'0'), b"abc");
        let record = format!("{} path={}\n", long.len() + 10, long);
        assert_eq!(record.len(), long.len() + 10);
        push(
            &mut out,
            &header(b"pax", record.len() as u64, b'x'),
            record.as_bytes(),
        );
        push(&mut out, &header(b"cut", 0, b'0'), b"");
        push(&mut out, &header(b"last", 0, b'0'), b"");
        let list = list_tar(&out).unwrap();
        let paths: Vec<&str> = list.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, [long.as_str(), long.as_str(), "last"]);
    }

    #[test]
    fn a_huge_declared_size_is_refused_instead_of_allocated() {
        let mut block = header(b"big", 0, b'0');
        block[124..136].copy_from_slice(&[
            0x80, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ]);
        seal(&mut block);
        let mut out = block.to_vec();
        out.extend([0; BLOCK]);
        assert!(list_tar(&out).unwrap_err().contains("middle"));

        let oversized = header(b"@LongLink", MAX_TAR_META_BYTES + 1, b'L');
        assert!(list_tar(&oversized).unwrap_err().contains("oversized"));
    }

    #[test]
    fn a_compressed_bomb_stops_at_the_budget_and_says_it_is_partial() {
        let content = vec![0u8; 100 * 1024];
        let bomb = gz(&tar(&[("a", &content), ("b", &content), ("c", &content)]));
        assert!(bomb.len() < 2_000);
        let decoder = flate2::read::MultiGzDecoder::new(&bomb[..]);
        let list = walk_tar(decoder, 150 * 1024, "tar.gz").unwrap();
        assert!(list.truncated);
        assert_eq!(list.total_entries, 2);
    }

    #[test]
    fn a_sparse_file_does_not_hide_the_ones_after_it() {
        // GNU's `--sparse`: a map in the header, continued in the blocks after it.
        let mut block = header(b"sp", 600, b'S');
        block[257..265].copy_from_slice(b"ustar  \0");
        block[482] = 1;
        block[483..494].copy_from_slice(format!("{:011o}", 1024 * 1024).as_bytes());
        seal(&mut block);
        let mut more = [0u8; BLOCK];
        more[0] = b'1';
        more[504] = 1;
        let mut out = block.to_vec();
        out.extend(more);
        more[504] = 0;
        out.extend(more);
        out.extend([7; 600]);
        out.extend(vec![0; padding(600) as usize]);
        let content = out.len();
        push(&mut out, &header(b"z", 1, b'0'), b"x");
        out.extend([0; BLOCK * 2]);
        let list = list_tar(&out).unwrap();
        let got: Vec<(&str, u64)> = list
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.size))
            .collect();
        assert_eq!(got, [("sp", 1024 * 1024), ("z", 1)]);
        assert!(!list.truncated);
        assert!(list_tar(&out[..BLOCK * 2]).is_err());
        assert!(list_tar(&out[..content - 600]).is_err());
    }

    #[test]
    fn a_cut_archive_is_not_shown_as_a_complete_one() {
        let plain = tar(&[("a", &[1; 600]), ("b", b"x")]);
        assert!(list_tar(&plain[..BLOCK * 3 + 100]).is_err());
        // Cut inside the content, where the next header read sees a clean end.
        assert!(list_tar(&plain[..BLOCK + 300]).is_err());
        let packed = gz(&plain);
        assert!(list_tar_gz(&packed[..packed.len() / 2]).is_err());
        // Cut inside a long-name record, or right after one.
        let mut long = tar(&[("a", b"x")]);
        long.truncate(BLOCK * 2);
        push(&mut long, &header(b"@LongLink", 300, b'L'), &[b'n'; 300]);
        for end in [long.len(), long.len() - 200, long.len() - 300] {
            assert!(list_tar(&long[..end]).is_err(), "{end}");
        }
    }
}
