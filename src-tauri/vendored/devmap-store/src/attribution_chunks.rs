//! How scoped attribution buckets are stored since schema v48:
//! `attribution_chunks`.
//!
//! v43 stored one row per bucket and generation, with the sample sites as JSON.
//! On DevCouncil that is 45,616 rows and 25 MiB a generation, copied in full by
//! every build whether or not a bucket changed, and the same path, symbol and
//! callee names are spelled out in every one of them.
//!
//! Here a scope's buckets, in callee order, are cut into runs, and a run is one
//! row: a compressed blob holding its strings once, on a validity range like an
//! edge or a ledger row. A build compares each run it derives with the open one
//! and writes only the runs that differ, so a generation that changed nothing
//! costs no row at all.
//!
//! # Where a run ends
//!
//! A run starts at the scope's first callee and at every callee whose hash is a
//! multiple of [`CHUNK_SPACING`]. The cut depends on the callee alone, so adding
//! or removing one changes the run it is in and no other; cutting every N
//! buckets would shift every later run. It also bounds what a point probe
//! decodes, however large the scope is.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension, Result};

use crate::db::refusal;
use crate::payload_codec::{compress_bytes, inflate_bytes};
use crate::scoped_attribution::{
    AttributionScopeKind, ScopedAttributionBucket, ScopedAttributionSite, ScopedBucketKey,
};

/// The mean number of buckets in a run of a large scope.
const CHUNK_SPACING: u64 = 256;

/// The first byte of an uncompressed run. A layout change takes a new value.
const CHUNK_FORMAT: u8 = 1;

fn kind_code(kind: AttributionScopeKind) -> i64 {
    match kind {
        AttributionScopeKind::File => 1,
        AttributionScopeKind::Package => 2,
        AttributionScopeKind::Lang => 3,
    }
}

fn kind_of(code: i64) -> Option<AttributionScopeKind> {
    match code {
        1 => Some(AttributionScopeKind::File),
        2 => Some(AttributionScopeKind::Package),
        3 => Some(AttributionScopeKind::Lang),
        _ => None,
    }
}

/// Whether `callee` starts a run (64-bit FNV-1a, folded so the low bits taken
/// here depend on every byte).
fn starts_chunk(callee: &str) -> bool {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in callee.as_bytes() {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash ^ (hash >> 32)).is_multiple_of(CHUNK_SPACING)
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// One run, before compression: the strings it uses, each once in the order
/// they are first met, then a row per bucket that names them by position.
fn encode_chunk(buckets: &[(&str, &ScopedAttributionBucket)]) -> Vec<u8> {
    fn intern<'a>(
        ids: &mut HashMap<&'a str, u64>,
        strings: &mut Vec<&'a str>,
        text: &'a str,
    ) -> u64 {
        *ids.entry(text).or_insert_with(|| {
            strings.push(text);
            strings.len() as u64 - 1
        })
    }
    let mut ids: HashMap<&str, u64> = HashMap::new();
    let mut strings: Vec<&str> = Vec::new();
    let mut rows = Vec::new();
    put_varint(&mut rows, buckets.len() as u64);
    for (callee, bucket) in buckets {
        put_varint(&mut rows, intern(&mut ids, &mut strings, callee));
        put_varint(&mut rows, u64::from(bucket.overflow_count));
        put_varint(&mut rows, bucket.sites.len() as u64);
        for site in &bucket.sites {
            for text in [
                &site.source_file,
                &site.source_symbol,
                &site.callee_name,
                &site.classification,
            ] {
                put_varint(&mut rows, intern(&mut ids, &mut strings, text));
            }
            // 0 is "no receiver", so an empty receiver stays a receiver.
            let receiver = site
                .receiver
                .as_deref()
                .map_or(0, |text| intern(&mut ids, &mut strings, text) + 1);
            put_varint(&mut rows, receiver);
        }
    }
    let mut out = vec![CHUNK_FORMAT];
    put_varint(&mut out, strings.len() as u64);
    for text in &strings {
        put_varint(&mut out, text.len() as u64);
        out.extend_from_slice(text.as_bytes());
    }
    out.extend_from_slice(&rows);
    out
}

/// A bounds-checked cursor over one uncompressed run.
struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn varint(&mut self) -> std::result::Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self
                .rest
                .split_first()
                .ok_or("an attribution run ends inside a number")?;
            self.rest = rest;
            let part = u64::from(byte & 0x7f);
            if shift == 63 && part > 1 {
                break;
            }
            value |= part << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("an attribution run holds a number over 64 bits".to_string())
    }

    /// A count of things that take at least one byte each, so a forged one is
    /// refused before anything is allocated for it.
    fn count(&mut self) -> std::result::Result<usize, String> {
        let count = self.varint()?;
        usize::try_from(count)
            .ok()
            .filter(|count| *count <= self.rest.len())
            .ok_or_else(|| format!("an attribution run declares {count} entries it does not hold"))
    }

    fn text(&mut self) -> std::result::Result<&'a str, String> {
        let len = self.count()?;
        let (text, rest) = self.rest.split_at(len);
        self.rest = rest;
        std::str::from_utf8(text)
            .map_err(|error| format!("an attribution run is not UTF-8: {error}"))
    }
}

/// Walk one uncompressed run and hand every bucket `wanted` accepts to `found`.
/// Buckets it does not are stepped over without building their strings.
fn decode_chunk(
    raw: &[u8],
    mut wanted: impl FnMut(&str) -> bool,
    mut found: impl FnMut(&str, ScopedAttributionBucket),
) -> std::result::Result<(), String> {
    let (&format, rest) = raw.split_first().ok_or("an attribution run is empty")?;
    if format != CHUNK_FORMAT {
        return Err(format!("an attribution run has unknown format {format}"));
    }
    let mut cursor = Cursor { rest };
    let strings = (0..cursor.count()?)
        .map(|_| cursor.text())
        .collect::<std::result::Result<Vec<&str>, String>>()?;
    let named = |id: u64| -> std::result::Result<&str, String> {
        usize::try_from(id)
            .ok()
            .and_then(|id| strings.get(id).copied())
            .ok_or_else(|| format!("an attribution run names string {id}, which it does not hold"))
    };
    for _ in 0..cursor.count()? {
        let callee = named(cursor.varint()?)?;
        let overflow_count = u32::try_from(cursor.varint()?)
            .map_err(|_| "an attribution run holds an overflow count over 32 bits".to_string())?;
        let keep = wanted(callee);
        let mut sites = Vec::new();
        for _ in 0..cursor.count()? {
            let file = named(cursor.varint()?)?;
            let symbol = named(cursor.varint()?)?;
            let site_callee = named(cursor.varint()?)?;
            let classification = named(cursor.varint()?)?;
            let receiver = match cursor.varint()? {
                0 => None,
                id => Some(named(id - 1)?),
            };
            if keep {
                sites.push(ScopedAttributionSite {
                    source_file: file.to_string(),
                    source_symbol: symbol.to_string(),
                    callee_name: site_callee.to_string(),
                    receiver: receiver.map(str::to_string),
                    classification: classification.to_string(),
                });
            }
        }
        if keep {
            found(
                callee,
                ScopedAttributionBucket {
                    sites,
                    overflow_count,
                },
            );
        }
    }
    if !cursor.rest.is_empty() {
        return Err("an attribution run has bytes after its last bucket".to_string());
    }
    Ok(())
}

/// `(scope kind, scope id, first callee)`: what names a run among the open ones.
type ChunkKey = (i64, String, String);

/// Writes one generation's buckets, keeping every open run that already says
/// the same thing.
pub(crate) struct AttributionWriter<'c> {
    conn: &'c Connection,
    generation: i64,
    /// Runs open before this generation that nothing it wrote has matched yet.
    open: HashMap<ChunkKey, i64>,
    /// Scopes this generation has written, so a second batch for one of them
    /// adds to it instead of standing beside it.
    written: HashSet<(i64, String)>,
}

impl<'c> AttributionWriter<'c> {
    pub(crate) fn new(conn: &'c Connection, generation: u32) -> Result<Self> {
        let mut open = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT scope_kind, scope_id, first_callee, chunk_id
               FROM attribution_chunks WHERE valid_to IS NULL",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            open.insert((row.get(0)?, row.get(1)?, row.get(2)?), row.get(3)?);
        }
        Ok(Self {
            conn,
            generation: i64::from(generation),
            open,
            written: HashSet::new(),
        })
    }

    /// Write a batch. A scope arrives whole; one that arrives again replaces the
    /// buckets the two batches share and keeps the rest.
    pub(crate) fn write(
        &mut self,
        buckets: &BTreeMap<ScopedBucketKey, ScopedAttributionBucket>,
    ) -> Result<()> {
        let mut entries = buckets.iter().peekable();
        while let Some((first, _)) = entries.peek().copied() {
            let mut scope: Vec<(&str, &ScopedAttributionBucket)> = Vec::new();
            while let Some((key, bucket)) = entries.next_if(|(key, _)| {
                key.scope_kind == first.scope_kind && key.scope_id == first.scope_id
            }) {
                scope.push((key.callee_name.as_str(), bucket));
            }
            let kind = kind_code(first.scope_kind);
            if self.written.insert((kind, first.scope_id.clone())) {
                self.write_scope(kind, &first.scope_id, &scope)?;
            } else {
                let mut merged = self.reopen_scope(kind, &first.scope_id)?;
                for (callee, bucket) in scope {
                    merged.insert(callee.to_string(), bucket.clone());
                }
                let scope: Vec<_> = merged.iter().map(|(c, b)| (c.as_str(), b)).collect();
                self.write_scope(kind, &first.scope_id, &scope)?;
            }
        }
        Ok(())
    }

    fn write_scope(
        &mut self,
        kind: i64,
        scope_id: &str,
        buckets: &[(&str, &ScopedAttributionBucket)],
    ) -> Result<()> {
        let mut start = 0;
        for end in 1..=buckets.len() {
            if end < buckets.len() && !starts_chunk(buckets[end].0) {
                continue;
            }
            let run = &buckets[start..end];
            start = end;
            let blob = compress_bytes(&encode_chunk(run), "attribution run")?;
            let key = (kind, scope_id.to_string(), run[0].0.to_string());
            if let Some(chunk_id) = self.open.remove(&key) {
                let same: bool = self
                    .conn
                    .prepare_cached(
                        "SELECT buckets = ?2 FROM attribution_chunks WHERE chunk_id = ?1",
                    )?
                    .query_row(params![chunk_id, blob], |row| row.get(0))?;
                if same {
                    continue;
                }
                self.retire(chunk_id)?;
            }
            self.conn
                .prepare_cached(
                    "INSERT INTO attribution_chunks
                         (scope_kind, scope_id, first_callee, bucket_count, valid_from, buckets)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?
                .execute(params![
                    kind,
                    scope_id,
                    key.2,
                    run.len() as i64,
                    self.generation,
                    blob
                ])?;
        }
        Ok(())
    }

    /// Read a scope's open runs back and offer them for matching again.
    fn reopen_scope(
        &mut self,
        kind: i64,
        scope_id: &str,
    ) -> Result<BTreeMap<String, ScopedAttributionBucket>> {
        let mut merged = BTreeMap::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT chunk_id, first_callee, buckets FROM attribution_chunks
              WHERE scope_kind = ?1 AND scope_id = ?2 AND valid_to IS NULL",
        )?;
        let mut rows = stmt.query(params![kind, scope_id])?;
        while let Some(row) = rows.next()? {
            let key = (kind, scope_id.to_string(), row.get(1)?);
            // Still in `open`: a run of the generation before that this one did
            // not write, so not part of what it has said about the scope.
            if self.open.contains_key(&key) {
                continue;
            }
            self.open.insert(key, row.get(0)?);
            let raw = inflate_bytes(row.get_ref(2)?.as_blob()?, "attribution run")?;
            decode_chunk(
                &raw,
                |_| true,
                |callee, bucket| {
                    merged.insert(callee.to_string(), bucket);
                },
            )
            .map_err(refusal)?;
        }
        Ok(merged)
    }

    /// End an open run at this generation; one this generation itself wrote was
    /// never visible to anyone, so it goes instead.
    fn retire(&self, chunk_id: i64) -> Result<()> {
        self.conn
            .prepare_cached(
                "DELETE FROM attribution_chunks WHERE chunk_id = ?1 AND valid_from = ?2",
            )?
            .execute(params![chunk_id, self.generation])?;
        self.conn
            .prepare_cached(
                "UPDATE attribution_chunks SET valid_to = ?2
                  WHERE chunk_id = ?1 AND valid_to IS NULL",
            )?
            .execute(params![chunk_id, self.generation])?;
        Ok(())
    }

    /// Close every run open before this generation that it did not write again.
    pub(crate) fn finish(mut self) -> Result<()> {
        for (_, chunk_id) in std::mem::take(&mut self.open) {
            self.retire(chunk_id)?;
        }
        Ok(())
    }
}

/// The runs visible at generation `?1`.
const VISIBLE: &str = "valid_from <= ?1 AND (valid_to IS NULL OR valid_to > ?1)";

/// Whether `generation` has any stored bucket.
pub(crate) fn has_buckets(conn: &Connection, generation: u32) -> Result<bool> {
    conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM attribution_chunks WHERE {VISIBLE})"),
        params![generation],
        |row| row.get(0),
    )
}

/// Every bucket of `generation`. `None` when a run does not decode: the caller
/// answers from the ledger, as it does for a generation without buckets.
pub(crate) fn load_all(
    conn: &Connection,
    generation: u32,
) -> Result<Option<HashMap<ScopedBucketKey, ScopedAttributionBucket>>> {
    let mut buckets = HashMap::new();
    let mut stmt = conn.prepare(&format!(
        "SELECT scope_kind, scope_id, buckets FROM attribution_chunks WHERE {VISIBLE}"
    ))?;
    let mut rows = stmt.query(params![generation])?;
    while let Some(row) = rows.next()? {
        let Some(scope_kind) = kind_of(row.get(0)?) else {
            return Ok(None);
        };
        let scope_id: String = row.get(1)?;
        let decoded = decode_blob(
            row.get_ref(2)?,
            |_| true,
            |callee, bucket| {
                crate::db::record_scoped_attribution_row_scan();
                buckets.insert(
                    ScopedBucketKey::new(scope_kind, scope_id.as_str(), callee),
                    bucket,
                );
            },
        );
        if decoded.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(buckets))
}

/// The buckets of `generation` that `keys` name; a key without one is absent
/// from the answer. `None` as for [`load_all`].
pub(crate) fn load_keys(
    conn: &Connection,
    generation: u32,
    keys: &[ScopedBucketKey],
) -> Result<Option<BTreeMap<ScopedBucketKey, ScopedAttributionBucket>>> {
    // Keys of one scope mostly fall in one run, so each run is decoded once.
    let mut by_chunk: BTreeMap<i64, HashMap<&str, &ScopedBucketKey>> = BTreeMap::new();
    {
        let mut locate = conn.prepare(&format!(
            "SELECT chunk_id FROM attribution_chunks
              WHERE scope_kind = ?2 AND scope_id = ?3 AND first_callee <= ?4 AND {VISIBLE}
              ORDER BY first_callee DESC LIMIT 1"
        ))?;
        let mut seen = HashSet::with_capacity(keys.len());
        for key in keys {
            if !seen.insert(key) {
                continue;
            }
            let chunk: Option<i64> = locate
                .query_row(
                    params![
                        generation,
                        kind_code(key.scope_kind),
                        key.scope_id,
                        key.callee_name
                    ],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(chunk) = chunk {
                by_chunk
                    .entry(chunk)
                    .or_default()
                    .insert(key.callee_name.as_str(), key);
            }
        }
    }
    let mut out = BTreeMap::new();
    let mut read = conn.prepare("SELECT buckets FROM attribution_chunks WHERE chunk_id = ?1")?;
    for (chunk, wanted) in &by_chunk {
        let decoded = read.query_row(params![chunk], |row| {
            Ok(decode_blob(
                row.get_ref(0)?,
                |callee| wanted.contains_key(callee),
                |callee, bucket| {
                    crate::db::record_scoped_attribution_row_scan();
                    out.insert(wanted[callee].clone(), bucket);
                },
            ))
        })?;
        if decoded.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(out))
}

/// `None` when the value is not a run this binary can read whole.
fn decode_blob(
    value: rusqlite::types::ValueRef<'_>,
    wanted: impl FnMut(&str) -> bool,
    found: impl FnMut(&str, ScopedAttributionBucket),
) -> Option<()> {
    let raw = inflate_bytes(value.as_blob().ok()?, "attribution run").ok()?;
    decode_chunk(&raw, wanted, found).ok()
}

/// Move the per-generation bucket rows v43 to v47 wrote onto runs, oldest
/// generation first, and empty the old table.
///
/// A generation with no rows, or with one whose JSON does not parse, is left
/// with no buckets: its readers answered from the ledger before and still do.
pub(crate) fn convert_bucket_rows(conn: &Connection) -> Result<()> {
    let generations: Vec<u32> = conn
        .prepare("SELECT id FROM generations ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for generation in generations {
        let buckets = bucket_rows(conn, generation)?.unwrap_or_default();
        let mut writer = AttributionWriter::new(conn, generation)?;
        writer.write(&buckets)?;
        writer.finish()?;
    }
    conn.execute("DELETE FROM generation_scoped_attribution_buckets", [])?;
    Ok(())
}

fn bucket_rows(
    conn: &Connection,
    generation: u32,
) -> Result<Option<BTreeMap<ScopedBucketKey, ScopedAttributionBucket>>> {
    let mut stmt = conn.prepare(
        "SELECT scope_kind, scope_id, callee_name, sites_json, overflow_count
           FROM generation_scoped_attribution_buckets
          WHERE generation_id = ?1",
    )?;
    let mut rows = stmt.query(params![generation])?;
    let mut buckets = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let Some(kind) = AttributionScopeKind::parse(row.get_ref(0)?.as_str()?) else {
            continue;
        };
        let Ok(sites) = serde_json::from_str(row.get_ref(3)?.as_str()?) else {
            return Ok(None);
        };
        buckets.insert(
            ScopedBucketKey::new(kind, row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            ScopedAttributionBucket {
                sites,
                overflow_count: u32::try_from(row.get::<_, i64>(4)?.max(0)).unwrap_or(u32::MAX),
            },
        );
    }
    Ok(Some(buckets))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(symbol: &str, callee: &str, receiver: Option<&str>) -> ScopedAttributionSite {
        ScopedAttributionSite {
            source_file: "a.py".to_string(),
            source_symbol: symbol.to_string(),
            callee_name: callee.to_string(),
            receiver: receiver.map(str::to_string),
            classification: "unresolved".to_string(),
        }
    }

    fn scope(
        id: &str,
        callees: impl IntoIterator<Item = usize>,
    ) -> BTreeMap<ScopedBucketKey, ScopedAttributionBucket> {
        callees
            .into_iter()
            .map(|n| {
                let callee = format!("callee_{n:05}");
                let bucket = ScopedAttributionBucket {
                    // An absent and an empty receiver are different sites.
                    sites: vec![
                        site("a.py::f", &callee, None),
                        site("a.py::é", &callee, Some("")),
                        site("a.py::g", &callee, Some("self")),
                    ],
                    overflow_count: n as u32,
                };
                (
                    ScopedBucketKey::new(AttributionScopeKind::Package, id, callee),
                    bucket,
                )
            })
            .collect()
    }

    fn store() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE attribution_chunks (
                 chunk_id INTEGER PRIMARY KEY, scope_kind INTEGER, scope_id TEXT,
                 first_callee TEXT, bucket_count INTEGER, valid_from INTEGER,
                 valid_to INTEGER, buckets BLOB,
                 CHECK (valid_to IS NULL OR valid_to > valid_from),
                 UNIQUE (scope_kind, scope_id, first_callee, valid_from));",
        )
        .unwrap();
        conn
    }

    fn save(
        conn: &Connection,
        generation: u32,
        batches: &[&BTreeMap<ScopedBucketKey, ScopedAttributionBucket>],
    ) {
        let mut writer = AttributionWriter::new(conn, generation).unwrap();
        for batch in batches {
            writer.write(batch).unwrap();
        }
        writer.finish().unwrap();
    }

    fn read(
        conn: &Connection,
        generation: u32,
    ) -> BTreeMap<ScopedBucketKey, ScopedAttributionBucket> {
        load_all(conn, generation)
            .unwrap()
            .unwrap()
            .into_iter()
            .collect()
    }

    fn rows(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM attribution_chunks", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn each_generation_reads_back_what_it_wrote_and_an_edit_rewrites_one_run() {
        let conn = store();
        let first = scope("pkg", 0..3000);
        save(&conn, 1, &[&first]);
        let runs = rows(&conn);
        assert!(runs > 4, "3000 buckets must span several runs, got {runs}");

        // The same buckets again: nothing written.
        save(&conn, 2, &[&first]);
        assert_eq!(rows(&conn), runs);

        // One callee fewer (not the first of its run): one run closed, one opened.
        let gone = (1..3000)
            .find(|n| !starts_chunk(&format!("callee_{n:05}")))
            .unwrap();
        let third = scope("pkg", (0..3000).filter(|n| *n != gone));
        save(&conn, 3, &[&third]);
        assert_eq!(rows(&conn), runs + 1);

        // The scope disappears.
        let fourth = scope("other", 0..3);
        save(&conn, 4, &[&fourth]);

        assert_eq!(read(&conn, 1), first);
        assert_eq!(read(&conn, 2), first);
        assert_eq!(read(&conn, 3), third);
        assert_eq!(read(&conn, 4), fourth);
        assert!(!has_buckets(&conn, 0).unwrap());

        // Every point probe agrees with the full read, at every generation, for
        // a present callee and for one between two present ones.
        for generation in 1..=4 {
            let all = read(&conn, generation);
            let mut keys: Vec<ScopedBucketKey> =
                first.keys().chain(fourth.keys()).cloned().collect();
            keys.push(ScopedBucketKey::new(
                AttributionScopeKind::Package,
                "pkg",
                "callee_00001x",
            ));
            keys.push(ScopedBucketKey::new(
                AttributionScopeKind::Package,
                "pkg",
                "a",
            ));
            let probed = load_keys(&conn, generation, &keys).unwrap().unwrap();
            assert_eq!(probed, all);
        }
    }

    #[test]
    fn a_scope_written_in_two_batches_holds_both() {
        let conn = store();
        save(&conn, 1, &[&scope("pkg", 0..700)]);
        let (low, high) = (scope("pkg", 100..600), scope("pkg", 400..900));
        save(&conn, 2, &[&low, &high]);
        assert_eq!(read(&conn, 1), scope("pkg", 0..700));
        assert_eq!(read(&conn, 2), scope("pkg", 100..900));
        let probed = load_keys(
            &conn,
            2,
            &scope("pkg", 0..1000).into_keys().collect::<Vec<_>>(),
        );
        assert_eq!(probed.unwrap().unwrap(), scope("pkg", 100..900));
    }

    #[test]
    fn a_damaged_run_is_refused_whole() {
        let buckets = scope("pkg", 0..5);
        let run: Vec<_> = buckets
            .iter()
            .map(|(k, b)| (k.callee_name.as_str(), b))
            .collect();
        let raw = encode_chunk(&run);
        let decodes = |bytes: &[u8]| decode_chunk(bytes, |_| true, |_, _| ()).is_ok();
        assert!(decodes(&raw));
        for len in 0..raw.len() {
            assert!(!decodes(&raw[..len]), "a run cut at {len} must not decode");
        }
        let mut longer = raw.clone();
        longer.push(0);
        assert!(!decodes(&longer));
        // A forged string count is refused before it is allocated for.
        assert!(!decodes(&[CHUNK_FORMAT, 0xff, 0xff, 0xff, 0xff, 0x7f]));

        let conn = store();
        save(&conn, 1, &[&buckets]);
        let keys: Vec<_> = buckets.keys().cloned().collect();
        conn.execute(
            "UPDATE attribution_chunks SET buckets = substr(buckets, 1, length(buckets) - 1)",
            [],
        )
        .unwrap();
        assert!(load_all(&conn, 1).unwrap().is_none());
        assert!(load_keys(&conn, 1, &keys).unwrap().is_none());
    }
}
