// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A read-only reader for the text fields of one IndexedDB object store, as
//! Chromium (and so Electron) keeps it on disk. GitHub Desktop holds its
//! repository list there and exports it nowhere else.
//!
//! It opens files for reading only and takes no lock, so it works while the
//! other app runs. Everything it reads is bounded and treated as untrusted.
//!
//! Formats, from outside in:
//! - LevelDB files: <https://github.com/google/leveldb/tree/main/doc>
//!   (`impl.md`, `log_format.md`, `table_format.md`)
//! - Snappy blocks: <https://github.com/google/snappy/blob/main/format_description.txt>
//! - IndexedDB keys: `content/browser/indexed_db/docs/leveldb_coding_scheme.md`
//!   in Chromium
//! - Values: V8's `src/objects/value-serializer.cc`, inside the envelope that
//!   Blink's `idb_value_wrapping.cc` describes

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

/// All of one database's files together. The origin's other databases share
/// them, so this is well above what a repository list alone needs.
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// What one pass over those files may unpack to. A small file can name one
/// block many times, so this bounds time as well as memory.
const MAX_DECODED_BYTES: u64 = 512 * 1024 * 1024;
/// What may be held at once: the store's own rows, and the names around them.
const MAX_KEPT_BYTES: usize = 64 * 1024 * 1024;
/// The app replaces its files as it writes, so a read can need another go.
const ATTEMPTS: usize = 6;
const TOO_LARGE: &str = "the database is too large to read";
const MAX_BLOCK_BYTES: usize = 64 * 1024 * 1024;
const MAX_VALUE_DEPTH: usize = 64;
const LOG_BLOCK: usize = 32 * 1024;
const TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const COMPARATOR: &[u8] = b"idb_cmp1";

/// The text fields of each record in the store, in no useful order.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StoreRows {
    pub rows: Vec<BTreeMap<String, String>>,
    /// Records that are there but whose value could not be read.
    pub unreadable: usize,
}

/// Reads `store` of the database called `database` from the LevelDB folder
/// `dir`. A read that failed, or that the app replaced files under, is tried
/// again.
pub(super) fn read_store(dir: &Path, database: &str, store: &str) -> Result<StoreRows, String> {
    let mut result = read_store_once(dir, database, store);
    for _ in 1..ATTEMPTS {
        if !result.as_ref().is_err_and(|error| error != TOO_LARGE) {
            break;
        }
        result = read_store_once(dir, database, store);
    }
    result
}

/// The newest version of each key, `None` where that version is a deletion.
type Newest = BTreeMap<Vec<u8>, (u64, Option<Vec<u8>>)>;

struct Kept {
    newest: Newest,
    /// What may still be kept, or `None` once something did not fit.
    left: Option<usize>,
}

impl Kept {
    fn new() -> Self {
        Self {
            newest: Newest::new(),
            left: Some(MAX_KEPT_BYTES),
        }
    }

    fn charge(&mut self, bytes: usize) -> bool {
        self.left = self.left.and_then(|left| left.checked_sub(bytes));
        self.left.is_some()
    }

    fn keep(&mut self, key: &[u8], sequence: u64, value: Option<&[u8]>) {
        if self.newest.get(key).is_some_and(|held| held.0 >= sequence)
            || !self.charge(key.len() + value.map_or(0, <[u8]>::len))
        {
            return;
        }
        let held = (sequence, value.map(<[u8]>::to_vec));
        self.newest.insert(key.to_vec(), held);
    }

    fn all_fitted(&self) -> Result<(), String> {
        self.left.map(|_| ()).ok_or_else(|| TOO_LARGE.to_owned())
    }
}

fn read_store_once(dir: &Path, database: &str, store: &str) -> Result<StoreRows, String> {
    let files = LiveFiles::read(dir)?;

    let mut names = Kept::new();
    files.visit(dir, &mut |key, sequence, value| {
        if let Some((_, 0, 0, rest)) = key_prefix(key) {
            if matches!(rest.first(), Some(&DATABASE_NAME | &STORE_METADATA)) {
                names.keep(key, sequence, value);
            }
        }
    })?;
    names.all_fitted()?;
    let mut databases = BTreeSet::new();
    let mut stores = BTreeSet::new();
    for (key, (_, value)) in &names.newest {
        let (Some((id, _, _, rest)), Some(value)) = (key_prefix(key), value) else {
            continue;
        };
        let mut rest = Bytes(rest);
        match (id, rest.byte()) {
            (0, Some(DATABASE_NAME)) => {
                let named = rest.utf16_be().and_then(|_origin| rest.utf16_be());
                if named.as_deref() == Some(database) {
                    databases.insert(little_endian(value));
                }
            }
            (1.., Some(STORE_METADATA)) => {
                if let (Some(store_id), Some(0)) = (rest.varint(), rest.byte()) {
                    if utf16_be(value) == store {
                        stores.insert((id, store_id));
                    }
                }
            }
            _ => {}
        }
    }
    stores.retain(|(database_id, _)| databases.contains(database_id));

    let mut records = Kept::new();
    files.visit(dir, &mut |key, sequence, value| {
        if let Some((database_id, store_id, STORE_DATA, _)) = key_prefix(key) {
            if stores.contains(&(database_id, store_id)) {
                records.keep(key, sequence, value);
            }
        }
    })?;
    // Rows can move from a log to a table that `files` does not know. That
    // changes the list of live files, so an unchanged list means none did.
    if LiveFiles::read(dir)? != files {
        return Err("its files kept changing".to_owned());
    }
    let mut found = StoreRows::default();
    for (_, value) in std::mem::take(&mut records.newest).into_values() {
        let Some(value) = value else { continue };
        match text_fields(&value) {
            Some(fields) => {
                records.charge(
                    fields
                        .iter()
                        .map(|(name, text)| name.len() + text.len())
                        .sum(),
                );
                records.all_fitted()?;
                found.rows.push(fields);
            }
            None => found.unreadable += 1,
        }
    }
    records.all_fitted()?;
    Ok(found)
}

// ---- IndexedDB keys ----

const DATABASE_NAME: u8 = 201;
const STORE_METADATA: u8 = 50;
const STORE_DATA: u64 = 1;

/// Splits a key into its database, object store and index ids, and the rest.
fn key_prefix(key: &[u8]) -> Option<(u64, u64, u64, &[u8])> {
    let mut key = Bytes(key);
    let lengths = key.byte()?;
    let database = little_endian(key.take(usize::from(lengths >> 5) + 1)?);
    let store = little_endian(key.take(usize::from((lengths >> 2) & 7) + 1)?);
    let index = little_endian(key.take(usize::from(lengths & 3) + 1)?);
    Some((database, store, index, key.0))
}

fn little_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .take(8)
        .rev()
        .fold(0, |value, &byte| (value << 8) | u64::from(byte))
}

fn utf16_be(bytes: &[u8]) -> String {
    let (pairs, _) = bytes.as_chunks();
    let units: Vec<u16> = pairs.iter().copied().map(u16::from_be_bytes).collect();
    String::from_utf16_lossy(&units)
}

// ---- Values ----

enum Value {
    Text(String),
    Other,
}

/// The top-level text fields of a stored object. `None` when it is not a plain
/// object, was moved to a file of its own for its size, or cannot be decoded.
fn text_fields(stored: &[u8]) -> Option<BTreeMap<String, String>> {
    let mut stored = Bytes(stored);
    stored.varint()?; // The record's version.
    match stored.0 {
        [0xff, 0x11, 0x02, compressed @ ..] => {
            let plain = unsnappy(compressed).ok()?;
            object_text_fields(Bytes(&plain))
        }
        _ => object_text_fields(stored),
    }
}

fn object_text_fields(mut value: Bytes) -> Option<BTreeMap<String, String>> {
    // Blink's version, then V8's. Newer versions of Blink add the place of a
    // trailer: one tag, a 64-bit offset and a 32-bit size.
    while value.0.first() == Some(&0xff) {
        value.byte()?;
        value.varint()?;
        if value.0.first() == Some(&0xfe) {
            value.take(13)?;
        }
    }
    if value.tag()? != b'o' {
        return None;
    }
    let mut fields = BTreeMap::new();
    value.properties(b'{', 0, &mut |name, field| {
        if let (Value::Text(name), Value::Text(field)) = (name, field) {
            fields.insert(name, field);
        }
    })?;
    Some(fields)
}

/// What is left to read. Every reader returns `None` at the end of the data.
#[derive(Clone, Copy)]
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|byte| byte[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn varint(&mut self) -> Option<u64> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn length(&mut self) -> Option<usize> {
        usize::try_from(self.varint()?).ok()
    }

    /// Bytes after their own length.
    fn prefixed(&mut self) -> Option<&'a [u8]> {
        let length = self.length()?;
        self.take(length)
    }

    fn utf16_be(&mut self) -> Option<String> {
        let units = self.length()?;
        self.take(units.checked_mul(2)?).map(utf16_be)
    }

    /// The next value's tag, past the padding that aligns two-byte text.
    fn tag(&mut self) -> Option<u8> {
        loop {
            match self.byte()? {
                0 => {}
                tag => return Some(tag),
            }
        }
    }

    /// Name and value pairs up to `end`, then the count that follows it.
    fn properties(
        &mut self,
        end: u8,
        depth: usize,
        each: &mut dyn FnMut(Value, Value),
    ) -> Option<()> {
        loop {
            let tag = self.tag()?;
            if tag == end {
                self.varint()?;
                return Some(());
            }
            let name = self.value(tag, depth)?;
            let tag = self.tag()?;
            let value = self.value(tag, depth)?;
            each(name, value);
        }
    }

    /// Reads one value of the kinds a stored record of plain data is made of.
    fn value(&mut self, tag: u8, depth: usize) -> Option<Value> {
        if depth >= MAX_VALUE_DEPTH {
            return None;
        }
        match tag {
            b'"' => {
                let latin1 = self.prefixed()?;
                return Some(Value::Text(latin1.iter().map(|&b| char::from(b)).collect()));
            }
            b'c' => {
                let (pairs, _) = self.prefixed()?.as_chunks();
                let units: Vec<u16> = pairs.iter().copied().map(u16::from_le_bytes).collect();
                return Some(Value::Text(String::from_utf16_lossy(&units)));
            }
            b'S' => {
                let utf8 = self.prefixed()?;
                return Some(Value::Text(String::from_utf8_lossy(utf8).into_owned()));
            }
            // A hole, undefined, null, true and false.
            b'-' | b'_' | b'0' | b'T' | b'F' => {}
            // Whole numbers, and a reference to an earlier object.
            b'I' | b'U' | b'^' => {
                self.varint()?;
            }
            // A number and a date.
            b'N' | b'D' => {
                self.take(8)?;
            }
            b'o' => self.properties(b'{', depth + 1, &mut |_, _| {})?,
            b'a' => {
                self.varint()?;
                self.properties(b'@', depth + 1, &mut |_, _| {})?;
                self.varint()?;
            }
            b'A' => {
                for _ in 0..self.varint()? {
                    let tag = self.tag()?;
                    self.value(tag, depth + 1)?;
                }
                self.properties(b'$', depth + 1, &mut |_, _| {})?;
                self.varint()?;
            }
            _ => return None,
        }
        Some(Value::Other)
    }
}

// ---- LevelDB ----

type Visit<'v> = dyn FnMut(&[u8], u64, Option<&[u8]>) + 'v;

/// The files that make up the database now. The folder can also hold replaced
/// ones, which would bring deleted records back.
#[derive(PartialEq, Eq)]
struct LiveFiles {
    tables: BTreeSet<u64>,
    /// Logs from this number on are not in a table yet.
    log_number: u64,
    previous_log: u64,
}

impl LiveFiles {
    fn read(dir: &Path) -> Result<Self, String> {
        let mut budget = MAX_TOTAL_BYTES;
        let current = read_file(&dir.join("CURRENT"), &mut budget)?;
        let manifest = std::str::from_utf8(&current)
            .ok()
            .map(str::trim_end)
            .filter(|name| {
                name.strip_prefix("MANIFEST-").is_some_and(|number| {
                    !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
                })
            })
            .ok_or("CURRENT names no manifest")?;
        let manifest = read_file(&dir.join(manifest), &mut budget)?;

        let mut live = Self {
            tables: BTreeSet::new(),
            log_number: 0,
            previous_log: 0,
        };
        let mut levels = BTreeSet::new();
        let mut comparator = None;
        for edit in log_records(&manifest)? {
            live.apply(Bytes(&edit), &mut levels, &mut comparator)
                .ok_or("the manifest is damaged")?;
        }
        if comparator.as_deref() != Some(COMPARATOR) {
            return Err("this is not an IndexedDB database".to_owned());
        }
        live.tables = levels.into_iter().map(|(_, number)| number).collect();
        Ok(live)
    }

    fn apply(
        &mut self,
        mut edit: Bytes,
        levels: &mut BTreeSet<(u64, u64)>,
        comparator: &mut Option<Vec<u8>>,
    ) -> Option<()> {
        while !edit.0.is_empty() {
            match edit.varint()? {
                1 => *comparator = Some(edit.prefixed()?.to_vec()),
                2 => self.log_number = edit.varint()?,
                // The next file number and the last sequence number.
                3 | 4 => {
                    edit.varint()?;
                }
                // Where the next compaction starts.
                5 => {
                    edit.varint()?;
                    edit.prefixed()?;
                }
                6 => {
                    levels.remove(&(edit.varint()?, edit.varint()?));
                }
                7 => {
                    levels.insert((edit.varint()?, edit.varint()?));
                    edit.varint()?; // Its size, then its first and last key.
                    edit.prefixed()?;
                    edit.prefixed()?;
                }
                9 => self.previous_log = edit.varint()?,
                _ => return None,
            }
        }
        Some(())
    }

    /// Calls `visit` with every version of every key, in no set order.
    fn visit(&self, dir: &Path, visit: &mut Visit) -> Result<(), String> {
        let mut budget = MAX_TOTAL_BYTES;
        let mut decoded = MAX_DECODED_BYTES;
        for number in &self.tables {
            let mut path = dir.join(format!("{number:06}.ldb"));
            if !path.is_file() {
                path = dir.join(format!("{number:06}.sst"));
            }
            visit_table(&read_file(&path, &mut budget)?, &mut decoded, visit).map_err(|error| {
                match error {
                    error if error == TOO_LARGE => error,
                    error => format!("{}: {error}", path.display()),
                }
            })?;
        }
        let mut current_log_seen = false;
        for path in std::fs::read_dir(dir)
            .map_err(|error| format!("{}: {error}", dir.display()))?
            .flatten()
            .map(|entry| entry.path())
        {
            let number = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".log"))
                .and_then(|number| number.parse::<u64>().ok());
            let Some(number) = number.filter(|&n| n >= self.log_number || n == self.previous_log)
            else {
                continue;
            };
            // A new database has not named its log yet.
            current_log_seen |= self.log_number == 0 || number == self.log_number;
            for batch in log_records(&read_file(&path, &mut budget)?)
                .map_err(|error| format!("{}: {error}", path.display()))?
            {
                visit_batch(Bytes(&batch), visit)
                    .ok_or_else(|| format!("{}: a write is damaged", path.display()))?;
            }
        }
        if !current_log_seen {
            return Err("its write log is missing".to_owned());
        }
        Ok(())
    }
}

fn read_file(path: &Path, budget: &mut u64) -> Result<Vec<u8>, String> {
    let failed = |error: std::io::Error| format!("{}: {error}", path.display());
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Opening a named pipe would otherwise wait for a writer for ever.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path).map_err(failed)?;
    if !file.metadata().map_err(failed)?.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let mut bytes = Vec::new();
    file.take(*budget + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    *budget = budget.checked_sub(bytes.len() as u64).ok_or(TOO_LARGE)?;
    Ok(bytes)
}

/// The records of a log file, which is also the manifest's format. One cut
/// short at the end is still being written, so it is left out.
fn log_records(log: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    const FULL: u8 = 1;
    const FIRST: u8 = 2;
    const MIDDLE: u8 = 3;
    const LAST: u8 = 4;
    let mut records = Vec::new();
    let mut open: Option<Vec<u8>> = None;
    for block in log.chunks(LOG_BLOCK) {
        let whole = block.len() == LOG_BLOCK;
        let mut block = Bytes(block);
        // Fewer bytes than a header, or zeroes, fill the end of a block.
        while block.0.len() >= 7 {
            let mut header = block;
            let (Some(checksum), Some(length)) = (header.u32(), header.take(2)) else {
                break;
            };
            let length = little_endian(length) as usize;
            let kind = header.0[0];
            if kind == 0 && length == 0 {
                break;
            }
            let Some(checked) = header.take(length + 1) else {
                // No record crosses into the next block, so only the last
                // block, while it is being filled, can be short of one.
                return if whole {
                    Err("a log record is damaged".to_owned())
                } else {
                    Ok(records)
                };
            };
            if unmask(checksum) != crc32c(checked) {
                return Err("a log record is damaged".to_owned());
            }
            let data = &checked[1..];
            match (kind, open.take()) {
                // A record left open here is one the app stopped writing.
                (FULL, _) => records.push(data.to_vec()),
                (FIRST, _) => open = Some(data.to_vec()),
                (MIDDLE, Some(mut record)) => {
                    record.extend_from_slice(data);
                    open = Some(record);
                }
                (LAST, Some(mut record)) => {
                    record.extend_from_slice(data);
                    records.push(record);
                }
                _ => return Err("a log record is damaged".to_owned()),
            }
            block = header;
        }
    }
    Ok(records)
}

fn visit_batch(mut batch: Bytes, visit: &mut Visit) -> Option<()> {
    let first = little_endian(batch.take(8)?);
    let count = batch.u32()?;
    for index in 0..u64::from(count) {
        let sequence = first.checked_add(index)?;
        match batch.byte()? {
            0 => visit(batch.prefixed()?, sequence, None),
            1 => visit(batch.prefixed()?, sequence, Some(batch.prefixed()?)),
            _ => return None,
        }
    }
    batch.0.is_empty().then_some(())
}

fn visit_table(table: &[u8], decoded: &mut u64, visit: &mut Visit) -> Result<(), String> {
    const DAMAGED: &str = "the table is damaged";
    let footer = table.last_chunk::<48>().ok_or(DAMAGED)?;
    if little_endian(&footer[40..]) != TABLE_MAGIC {
        return Err(DAMAGED.to_owned());
    }
    let mut handles = Bytes(&footer[..40]);
    block_handle(&mut handles).ok_or(DAMAGED)?; // The filters.
    let index = block_handle(&mut handles).ok_or(DAMAGED)?;
    let mut blocks = Vec::new();
    visit_block(&table_block(table, index, decoded)?, |_, handle| {
        blocks.push(block_handle(&mut Bytes(handle))?);
        Some(())
    })
    .ok_or(DAMAGED)?;
    let mut keys_fit = true;
    for handle in blocks {
        visit_block(&table_block(table, handle, decoded)?, |key, value| {
            // The key ends in its sequence number and whether it is a value.
            // A long key costs a few bytes when it shares the one before, so
            // its whole length counts.
            let left = decoded.checked_sub(key.len() as u64);
            keys_fit = left.is_some();
            *decoded = left?;
            let (key, trailer) = key.split_last_chunk::<8>()?;
            let trailer = u64::from_le_bytes(*trailer);
            match trailer & 0xff {
                0 => visit(key, trailer >> 8, None),
                1 => visit(key, trailer >> 8, Some(value)),
                _ => return None,
            }
            Some(())
        })
        .ok_or(if keys_fit { DAMAGED } else { TOO_LARGE })?;
    }
    Ok(())
}

/// Where a block starts and how long it is.
fn block_handle(bytes: &mut Bytes) -> Option<(usize, usize)> {
    Some((bytes.length()?, bytes.length()?))
}

fn table_block(
    table: &[u8],
    (offset, length): (usize, usize),
    decoded: &mut u64,
) -> Result<Vec<u8>, String> {
    let checked = (|| {
        let mut rest = Bytes(table.get(offset..)?);
        let checked = rest.take(length.checked_add(1)?)?;
        (unmask(rest.u32()?) == crc32c(checked)).then_some(checked)
    })()
    .ok_or("a block is damaged")?;
    let (kind, block) = checked.split_last().ok_or("a block is damaged")?;
    let block = match kind {
        0 => block.to_vec(),
        1 => unsnappy(block)?,
        _ => return Err("a block uses a compression Waylode does not read".to_owned()),
    };
    *decoded = decoded
        .checked_sub((checked.len() + block.len()) as u64)
        .ok_or(TOO_LARGE)?;
    Ok(block)
}

/// Entries share the start of their key with the one before.
fn visit_block(block: &[u8], mut each: impl FnMut(&[u8], &[u8]) -> Option<()>) -> Option<()> {
    let (entries, restarts) = block.split_last_chunk::<4>()?;
    let restarts = (u32::from_le_bytes(*restarts) as usize).checked_mul(4)?;
    let mut entries = Bytes(entries.get(..entries.len().checked_sub(restarts)?)?);
    let mut key = Vec::new();
    while !entries.0.is_empty() {
        let shared = entries.length()?;
        let own = entries.length()?;
        let value = entries.length()?;
        if shared > key.len() {
            return None;
        }
        key.truncate(shared);
        key.extend_from_slice(entries.take(own)?);
        each(&key, entries.take(value)?)?;
    }
    Some(())
}

fn unsnappy(compressed: &[u8]) -> Result<Vec<u8>, String> {
    try_unsnappy(Bytes(compressed)).ok_or_else(|| "compressed data is damaged".to_owned())
}

fn try_unsnappy(mut input: Bytes) -> Option<Vec<u8>> {
    let length = input.length().filter(|&length| length <= MAX_BLOCK_BYTES)?;
    let mut output = Vec::new();
    while !input.0.is_empty() {
        let tag = input.byte()?;
        let high = usize::from(tag >> 2);
        let (offset, count) = match tag & 3 {
            0 => {
                let count = match high {
                    0..=59 => high,
                    _ => little_endian(input.take(high - 59)?) as usize,
                };
                output.extend_from_slice(input.take(count.checked_add(1)?)?);
                if output.len() > length {
                    return None;
                }
                continue;
            }
            1 => (
                ((high >> 3) << 8) | usize::from(input.byte()?),
                (high & 7) + 4,
            ),
            2 => (little_endian(input.take(2)?) as usize, high + 1),
            _ => (little_endian(input.take(4)?) as usize, high + 1),
        };
        if offset == 0 || output.len() + count > length {
            return None;
        }
        // The copy can overlap what it writes, so go byte by byte.
        let from = output.len().checked_sub(offset)?;
        for index in from..from + count {
            output.push(output[index]);
        }
    }
    (output.len() == length).then_some(output)
}

/// LevelDB stores checksums rotated and offset.
fn unmask(checksum: u32) -> u32 {
    checksum.wrapping_sub(0xa282_ead8).rotate_left(15)
}

fn crc32c(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0_u32; 256];
        let mut index = 0;
        while index < 256 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 8 {
                value = (value >> 1) ^ (0x82f6_3b78 * (value & 1));
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    !bytes.iter().fold(!0_u32, |crc, &byte| {
        (crc >> 8) ^ TABLE[usize::from(crc as u8 ^ byte)]
    })
}

#[cfg(test)]
#[path = "chromium_idb_tests.rs"]
pub(super) mod tests;
