// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writes the small zip files the tests read.

use std::io::Write;

pub(crate) fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
    build_with(files, true)
}

pub(crate) fn build_with(files: &[(&str, &[u8])], deflate: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, content) in files {
        let mut crc = flate2::Crc::new();
        crc.update(content);
        let data = if deflate {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(content).unwrap();
            encoder.finish().unwrap()
        } else {
            content.to_vec()
        };
        // Flags, method, time and date, checksum, sizes, name and extra length:
        // the run both headers share.
        let mut shared = Vec::new();
        shared.extend([0, 0, if deflate { 8 } else { 0 }, 0, 0, 0, 0, 0]);
        shared.extend(crc.sum().to_le_bytes());
        shared.extend((data.len() as u32).to_le_bytes());
        shared.extend((content.len() as u32).to_le_bytes());
        shared.extend((name.len() as u16).to_le_bytes());
        shared.extend([0, 0]);

        let local = out.len() as u32;
        out.extend(b"PK\x03\x04\x14\0");
        out.extend(&shared);
        out.extend(name.as_bytes());
        out.extend(&data);

        central.extend(b"PK\x01\x02\x14\0\x14\0");
        central.extend(&shared);
        central.extend([0; 10]);
        central.extend(local.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let start = out.len() as u32;
    let count = (files.len() as u16).to_le_bytes();
    out.extend(&central);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count);
    out.extend(count);
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0, 0]);
    out
}
