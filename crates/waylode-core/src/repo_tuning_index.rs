//! Core Git index header and index-file shape inspection.

pub mod index_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexHeader {
    pub version: u32,
    pub entries: u32,
}

pub fn parse_index_header(bytes: &[u8]) -> Result<IndexHeader, String> {
    if bytes.len() < 12 {
        return Err("index file shorter than 12-byte header".into());
    }
    if &bytes[0..4] != b"DIRC" {
        return Err("index file missing DIRC signature".into());
    }
    let version = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let entries = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    Ok(IndexHeader { version, entries })
}
