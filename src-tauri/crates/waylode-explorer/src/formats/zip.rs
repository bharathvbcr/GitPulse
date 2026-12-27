// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Zip containers, read from the central directory only.
//!
//! The bytes are attacker-controlled: every offset is checked, no buffer is
//! sized from a declared length, and an entry is inflated only up to the cap
//! its caller names.

use std::io::Read;

const EOCD_LEN: usize = 22;
const CENTRAL_LEN: usize = 46;
const LOCAL_LEN: usize = 30;
const ZIP64_LOCATOR_LEN: usize = 20;

#[derive(Debug, Clone)]
pub(crate) struct ZipEntry {
    pub name: String,
    pub size: u64,
    compressed: u64,
    method: u16,
    encrypted: bool,
    crc32: u32,
    /// Offset of the local header in the file, not checked until it is read.
    local: u64,
}

pub(crate) struct Directory {
    /// The first `max_entries` of them.
    pub entries: Vec<ZipEntry>,
    pub total: usize,
}

const DAMAGED: &str = "The archive's file list is damaged.";

fn bytes_at<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes_at(bytes, at).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes_at(bytes, at).map(u32::from_le_bytes)
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    bytes_at(bytes, at).map(u64::from_le_bytes)
}

fn end_record(bytes: &[u8]) -> Option<usize> {
    let last = bytes.len().checked_sub(EOCD_LEN)?;
    let first = last.saturating_sub(usize::from(u16::MAX));
    (first..=last).rev().find(|&at| {
        bytes[at..].starts_with(b"PK\x05\x06")
            && u16_at(bytes, at + 20)
                .is_some_and(|comment| at + EOCD_LEN + usize::from(comment) <= bytes.len())
    })
}

struct Extent {
    /// Entry count as declared; `None` for a 16-bit count that may have wrapped.
    count: u64,
    wraps: bool,
    size: u64,
    offset: u64,
    /// Where the directory has to end.
    end: usize,
}

fn extent(bytes: &[u8]) -> Result<Extent, String> {
    let not_zip = || "The file is not a zip archive.".to_string();
    let end = end_record(bytes).ok_or_else(not_zip)?;
    let read = || {
        Some(Extent {
            count: u64::from(u16_at(bytes, end + 10)?),
            wraps: true,
            size: u64::from(u32_at(bytes, end + 12)?),
            offset: u64::from(u32_at(bytes, end + 16)?),
            end,
        })
    };
    let small = read().ok_or_else(not_zip)?;
    // Zip64 puts its own end record, and a pointer to it, before the old one.
    let zip64 = end.checked_sub(ZIP64_LOCATOR_LEN).and_then(|locator| {
        if !bytes[locator..].starts_with(b"PK\x06\x07") {
            return None;
        }
        let declared = usize::try_from(u64_at(bytes, locator + 8)?).ok();
        // Data in front of the archive moves the record away from its stated
        // offset; it is then directly before the locator.
        [declared, locator.checked_sub(56)]
            .into_iter()
            .flatten()
            .find(|&at| {
                bytes
                    .get(at..)
                    .is_some_and(|rest| rest.starts_with(b"PK\x06\x06"))
            })
            .and_then(|at| {
                Some(Extent {
                    count: u64_at(bytes, at.checked_add(32)?)?,
                    wraps: false,
                    size: u64_at(bytes, at.checked_add(40)?)?,
                    offset: u64_at(bytes, at.checked_add(48)?)?,
                    end: at,
                })
            })
    });
    Ok(zip64.unwrap_or(small))
}

/// Reads the central directory. An archive whose records do not add up to the
/// count it declares is refused rather than listed in part.
pub(crate) fn read_directory(bytes: &[u8], max_entries: usize) -> Result<Directory, String> {
    let extent = extent(bytes)?;
    let start = usize::try_from(extent.size)
        .ok()
        .and_then(|size| extent.end.checked_sub(size))
        .ok_or(DAMAGED)?;
    // Bytes in front of the archive (a self-extractor's program) shift every
    // stored offset by the same amount.
    let shift = (start as u64).checked_sub(extent.offset).ok_or(DAMAGED)?;

    let mut directory = Directory {
        entries: Vec::new(),
        total: 0,
    };
    let mut at = start;
    while at < extent.end {
        let (entry, next) = central_entry(&bytes[..extent.end], at, shift).ok_or(DAMAGED)?;
        directory.total += 1;
        if directory.entries.len() < max_entries {
            directory.entries.push(entry);
        }
        at = next;
    }
    let total = directory.total as u64;
    let agrees = if extent.wraps {
        total & 0xffff == extent.count
    } else {
        total == extent.count
    };
    if !agrees {
        return Err(DAMAGED.into());
    }
    Ok(directory)
}

fn central_entry(bytes: &[u8], at: usize, shift: u64) -> Option<(ZipEntry, usize)> {
    if !bytes.get(at..)?.starts_with(b"PK\x01\x02") {
        return None;
    }
    let name_len = usize::from(u16_at(bytes, at + 28)?);
    let extra_len = usize::from(u16_at(bytes, at + 30)?);
    let comment_len = usize::from(u16_at(bytes, at + 32)?);
    let name_at = at.checked_add(CENTRAL_LEN)?;
    let extra_at = name_at.checked_add(name_len)?;
    let comment_at = extra_at.checked_add(extra_len)?;
    let next = comment_at.checked_add(comment_len)?;
    if next > bytes.len() {
        return None;
    }
    let mut entry = ZipEntry {
        name: String::from_utf8_lossy(&bytes[name_at..extra_at]).into_owned(),
        size: u64::from(u32_at(bytes, at + 24)?),
        compressed: u64::from(u32_at(bytes, at + 20)?),
        method: u16_at(bytes, at + 10)?,
        encrypted: u16_at(bytes, at + 8)? & 1 != 0,
        crc32: u32_at(bytes, at + 16)?,
        local: u64::from(u32_at(bytes, at + 42)?),
    };
    zip64_fields(&bytes[extra_at..comment_at], &mut entry)?;
    entry.local = entry.local.checked_add(shift)?;
    Some((entry, next))
}

/// Replaces each field that says "too large for 32 bits" with its value from
/// the zip64 extra field, in the order the format fixes.
fn zip64_fields(mut extra: &[u8], entry: &mut ZipEntry) -> Option<()> {
    const HUGE: u64 = u32::MAX as u64;
    if entry.size != HUGE && entry.compressed != HUGE && entry.local != HUGE {
        return Some(());
    }
    while extra.len() >= 4 {
        let id = u16_at(extra, 0)?;
        let len = usize::from(u16_at(extra, 2)?);
        let body = extra.get(4..4 + len)?;
        if id == 1 {
            let mut at = 0;
            for field in [&mut entry.size, &mut entry.compressed, &mut entry.local] {
                if *field == HUGE {
                    *field = u64_at(body, at)?;
                    at += 8;
                }
            }
            return Some(());
        }
        extra = &extra[4 + len..];
    }
    // No zip64 field: the values are what they say.
    Some(())
}

/// The content of one entry, at most `cap` bytes. The size and checksum have to
/// match the directory: what was listed is what is read.
pub(crate) fn read_entry(bytes: &[u8], entry: &ZipEntry, cap: usize) -> Result<Vec<u8>, String> {
    let name = &entry.name;
    if entry.encrypted {
        return Err(format!("\"{name}\" is encrypted."));
    }
    if entry.size > cap as u64 {
        return Err(format!("\"{name}\" is larger than {}.", show_size(cap)));
    }
    let data = (|| {
        let at = usize::try_from(entry.local).ok()?;
        if !bytes.get(at..)?.starts_with(b"PK\x03\x04") {
            return None;
        }
        // The local header's own lengths: its extra field may differ.
        let name_len = usize::from(u16_at(bytes, at.checked_add(26)?)?);
        let extra_len = usize::from(u16_at(bytes, at.checked_add(28)?)?);
        let from = at.checked_add(LOCAL_LEN + name_len + extra_len)?;
        let to = from.checked_add(usize::try_from(entry.compressed).ok()?)?;
        bytes.get(from..to)
    })()
    .ok_or_else(|| format!("\"{name}\" is damaged in the archive."))?;

    let mut out = Vec::new();
    // One byte past the declared size is enough to catch a lie, and keeps the
    // work an entry can cause to what it says it holds.
    let limit = entry.size.saturating_add(1);
    let read = match entry.method {
        0 => data.take(limit).read_to_end(&mut out),
        8 => flate2::read::DeflateDecoder::new(data)
            .take(limit)
            .read_to_end(&mut out),
        other => {
            return Err(format!(
                "\"{name}\" uses a compression method Waylode cannot read ({other})."
            ))
        }
    };
    let mut crc = flate2::Crc::new();
    crc.update(&out);
    if read.is_err() || out.len() as u64 != entry.size || crc.sum() != entry.crc32 {
        return Err(format!("\"{name}\" is damaged in the archive."));
    }
    Ok(out)
}

pub(crate) fn show_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MB", bytes / (1024 * 1024))
    } else {
        format!("{} KB", bytes / 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testzip;
    use super::*;

    #[test]
    fn reads_stored_and_deflated_entries() {
        let text = "hello ".repeat(100);
        for deflate in [false, true] {
            let zip = testzip::build_with(&[("a.txt", text.as_bytes())], deflate);
            let dir = read_directory(&zip, 10).unwrap();
            let got = read_entry(&zip, &dir.entries[0], 10_000).unwrap();
            assert_eq!(got, text.as_bytes());
        }
    }

    #[test]
    fn a_declared_size_is_not_trusted_and_the_cap_holds() {
        let zeros = vec![0u8; 5 * 1024 * 1024];
        let zip = testzip::build_with(&[("bomb", &zeros)], true);
        let mut entry = read_directory(&zip, 1).unwrap().entries.remove(0);
        assert!(read_entry(&zip, &entry, 1024)
            .unwrap_err()
            .contains("larger"));
        // The directory lies about the size: inflating stops one byte past it.
        entry.size = 10;
        assert!(read_entry(&zip, &entry, 1024)
            .unwrap_err()
            .contains("damaged"));
    }

    #[test]
    fn content_that_does_not_match_its_checksum_is_refused() {
        let mut zip = testzip::build_with(&[("a.txt", b"hello")], false);
        let at = zip.windows(5).position(|w| w == b"hello").unwrap();
        zip[at] = b'j';
        let entry = &read_directory(&zip, 1).unwrap().entries[0];
        assert!(read_entry(&zip, entry, 100).is_err());
    }

    #[test]
    fn data_in_front_of_the_archive_is_tolerated() {
        let mut zip = b"#!/bin/sh\nexec java -jar\n".to_vec();
        zip.extend(testzip::build(&[("a.txt", b"hello")]));
        let dir = read_directory(&zip, 10).unwrap();
        assert_eq!(read_entry(&zip, &dir.entries[0], 100).unwrap(), b"hello");
    }

    #[test]
    fn a_count_that_does_not_match_the_records_is_refused() {
        let mut zip = testzip::build(&[("a", b"1"), ("b", b"2")]);
        let end = end_record(&zip).unwrap();
        zip[end + 10] = 1;
        assert_eq!(read_directory(&zip, 10).err().unwrap(), DAMAGED);
    }

    #[test]
    fn entries_past_the_limit_are_counted() {
        let zip = testzip::build(&[("a", b""), ("b", b""), ("c", b"")]);
        let dir = read_directory(&zip, 2).unwrap();
        assert_eq!((dir.entries.len(), dir.total), (2, 3));
    }

    #[test]
    fn zip64_sizes_and_end_record_are_read() {
        // Rewrites a one-entry archive so its size lives in the zip64 field and
        // its counts live in the zip64 end record.
        let plain = testzip::build_with(&[("a.txt", b"hello")], false);
        let end = end_record(&plain).unwrap();
        let start = u32_at(&plain, end + 16).unwrap() as usize;
        let mut central = plain[start..end].to_vec();
        central[24..28].copy_from_slice(&[0xff; 4]);
        central[30] = 12;
        central.extend([1, 0, 8, 0]);
        central.extend(5u64.to_le_bytes());
        let mut zip = plain[..start].to_vec();
        zip.extend(&central);
        let record = zip.len() as u64;
        zip.extend(b"PK\x06\x06");
        zip.extend([0u8; 28]);
        for value in [1u64, central.len() as u64, start as u64] {
            zip.extend(value.to_le_bytes());
        }
        zip.extend(b"PK\x06\x07\0\0\0\0");
        zip.extend(record.to_le_bytes());
        zip.extend([1, 0, 0, 0]);
        zip.extend(b"PK\x05\x06\0\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\0\0");
        let dir = read_directory(&zip, 10).unwrap();
        assert_eq!(dir.entries[0].size, 5);
        assert_eq!(read_entry(&zip, &dir.entries[0], 100).unwrap(), b"hello");
    }
}
