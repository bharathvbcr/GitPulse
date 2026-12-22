use super::Store;
#[cfg(feature = "parse")]
use super::{
    bucket_identities, charge, claim_matching_candidate, decode_stored_outcome, edge_tuple_ref,
    lock_conn, payload_digest, refusal, stored_is_parse_failure, validate_head_sha, EdgeTuple,
    GenerationSidecars, GenerationWriteOpts, PersistFastPathStats, RowSetDigest, StoredPayload,
    UnresolvedTuple, WriteBreakdown,
};
#[cfg(feature = "parse")]
use crate::payload_codec::{
    compress_document, decode_value, entry_wiring_json, entry_wiring_of_document,
};
#[cfg(feature = "parse")]
use crate::schema::BUILD_HISTORY_RETENTION;
#[cfg(feature = "parse")]
use devmap_analyze::model::AnalysisSummary;
#[cfg(feature = "parse")]
use devmap_extract::model::{confidence_millis, Confidence, EdgeKind, Extraction};
#[cfg(feature = "parse")]
use devmap_resolve::interned::{ResolutionView, UnresolvedRef};
#[cfg(feature = "parse")]
use devmap_resolve::model::{
    Resolution, ResolutionResult, ResolvedEdge, UnresolvedClass, UnresolvedKind,
    UnresolvedReference,
};
#[cfg(feature = "parse")]
use rusqlite::OptionalExtension;
#[cfg(feature = "parse")]
use rusqlite::{params, params_from_iter, Connection, Result, ToSql};
#[cfg(feature = "parse")]
use std::collections::BTreeMap;
#[cfg(feature = "parse")]
use std::path::Path;
#[cfg(feature = "parse")]
use std::sync::{mpsc, Mutex, PoisonError};

#[cfg(feature = "parse")]
const FTS_CHUNK_SIZE: usize = 50;

#[cfg(feature = "parse")]
const FTS_50_SQL: &str = concat!(
    "INSERT INTO nodes_fts (rowid, name, qualified_name, path) VALUES ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?)"
);

#[cfg(feature = "parse")]
const ASK_FTS_50_SQL: &str = concat!(
    "INSERT INTO ask_fts (rowid, name, qualified_name, docstring) VALUES ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), ",
    "(?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?), (?, ?, ?, ?)"
);

#[cfg(feature = "parse")]
const ASK_BODY_FTS_50_SQL: &str = concat!(
    "INSERT INTO ask_body_fts (rowid, body) VALUES ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?), ",
    "(?, ?), (?, ?), (?, ?), (?, ?), (?, ?)"
);

#[cfg(feature = "parse")]
const LITERAL_INSERT_SQL: &str = "INSERT OR IGNORE INTO payload_literals
    (payload_id, line, span_start, value, qualified_name, symbol_name)
 VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

/// How many extractions may be handed to the serializer threads, per thread,
/// ahead of the one being inserted. The window of a write is this times the
/// threads it started.
///
/// Two, so a thread that finishes while the inserting thread is busy inserting
/// has the next extraction already waiting for it, and a slow head-of-line
/// extraction does not leave the other threads idle for want of work to take.
/// More would only be more extractions in flight; it is the multiplier of the
/// `W × one payload` term of the bound in [`Store::save_generation_tuned`].
#[cfg(feature = "parse")]
const PAYLOAD_WINDOW_PER_THREAD: usize = 2;

/// What `generations.analysis_json` holds: the analysis summary, flattened, and
/// the epoch of the resolver that produced the generation's edges. See
/// `Store::latest_generation_resolver_stamp` for the reader.
#[cfg(feature = "parse")]
#[derive(serde::Serialize)]
struct StampedAnalysis<'a> {
    #[serde(flatten)]
    summary: &'a AnalysisSummary,
    resolver_epoch: &'static str,
}

/// The most actual JSON, in bytes, the write holds that has been serialized and
/// not yet inserted before it stops handing out more extractions.
///
/// 64 MiB: about a thousand typical payloads (54 KB), so a normal build never
/// reaches it and keeps its threads busy; and small enough that a build of
/// hostile files -- a 1 MiB Python file of empty suites measured 13.9 MB --
/// holds a bounded number of them where a count would have held them all.
/// Counted in the bytes of the documents themselves, as they arrive, never
/// estimated from the source: no estimate of a document's size from its input
/// held against valid JavaScript, Go and Python inputs that made it 699 to
/// 34,334 times larger.
#[cfg(feature = "parse")]
const PAYLOAD_WINDOW_JSON_BYTES: usize = 64 * 1024 * 1024;

/// What [`Store::ensure_payload_id`] found for an extraction's identity.
///
/// The rows derived from a payload -- its symbols, its literals, its full-text
/// entries -- are written when the payload is, so the write must know whether
/// this call made it.
#[cfg(feature = "parse")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PayloadState {
    /// A new row: its derived rows do not exist yet.
    New,
    /// An existing row, left as it was: its identity includes the digest of the
    /// documents in hand, so it is this extraction and its derived rows are
    /// already stored.
    Reused,
}

/// The documents a fresh `file_payloads` row holds for one extraction: two JSON
/// texts, the extraction compressed, and what `affected_tests` reads of it.
#[cfg(feature = "parse")]
pub(crate) struct PayloadJson {
    pub(crate) parse_outcome: String,
    pub(crate) engine: String,
    /// The extraction's JSON as a zstd frame ([`compress_document`]), made where
    /// the JSON is made, on a serializer thread, so compression never runs on
    /// the thread holding the writer lock.
    pub(crate) extraction: Vec<u8>,
    /// Bytes of the JSON `extraction` was compressed from. The window budget is
    /// counted in this, not in the frame's length: the budget bounds what a
    /// serializer thread had to hold while it made the document, which is the
    /// text, and a ratio that varies with the content must not vary the bound.
    pub(crate) extraction_json_bytes: usize,
    /// [`entry_wiring_json`] of the extraction.
    pub(crate) entry_wiring: String,
    /// [`payload_digest`] of the three documents *as text*, taken before the
    /// extraction is compressed, where they are made, so that it is computed on
    /// a serializer thread and never on the one holding the writer lock, and so
    /// no document can be paired with another's digest. Compression is beneath
    /// identity: the digest a v28 store stamped on a payload is the digest of
    /// the same payload at v29.
    pub(crate) digest: [u8; 16],
    /// HTTP client call sites scanned from `extraction.source_code` on the
    /// serializer thread, or `None` when `source_code` was absent.
    pub(crate) route_sites: Option<devmap_extract::route_sites::ScannedRouteSites>,
}

#[cfg(feature = "parse")]
impl PayloadJson {
    fn new(
        parse_outcome: String,
        engine: String,
        extraction: &str,
        entry_wiring: String,
    ) -> Result<Self> {
        let digest = payload_digest(&parse_outcome, &engine, extraction);
        Ok(Self {
            parse_outcome,
            engine,
            extraction: compress_document(extraction)?,
            extraction_json_bytes: extraction.len(),
            entry_wiring,
            digest,
            route_sites: None,
        })
    }
}

#[cfg(all(test, feature = "parse"))]
impl PayloadJson {
    /// A document set of `bytes` bytes, for a test that plays the serializer
    /// threads itself.
    pub(super) fn sized(bytes: usize) -> Self {
        Self::new(
            String::new(),
            String::new(),
            &"x".repeat(bytes),
            "[]".to_string(),
        )
        .expect("a document of x's compresses")
    }
}

/// What an outcome holds in memory that the budget is counted in: the bytes of
/// its three documents. An error holds none.
#[cfg(feature = "parse")]
fn json_bytes(outcome: &Result<PayloadJson>) -> usize {
    outcome.as_ref().map_or(0, |documents| {
        documents.parse_outcome.len() + documents.engine.len() + documents.extraction_json_bytes
    })
}

/// Produces one extraction's [`PayloadJson`]. The signature a serializer must
/// have to be swapped in through [`PayloadTuning`].
#[cfg(feature = "parse")]
pub(super) type PayloadSerializer = fn(&Extraction) -> Result<PayloadJson>;

/// How a write serializes its fresh payloads. `default()` is production.
#[cfg(feature = "parse")]
pub(super) struct PayloadTuning {
    /// Serializer threads the write starts, once. Must be at least one; one
    /// serializes on the writing thread and starts none.
    pub(super) threads: usize,
    /// Actual JSON bytes held, serialized and not yet inserted, past which no
    /// further extraction is handed out (see [`PAYLOAD_WINDOW_JSON_BYTES`]).
    pub(super) window_bytes: usize,
    pub(super) serialize: PayloadSerializer,
}

#[cfg(feature = "parse")]
impl Default for PayloadTuning {
    fn default() -> Self {
        Self {
            threads: default_payload_threads(),
            window_bytes: PAYLOAD_WINDOW_JSON_BYTES,
            serialize: serialize_payload,
        }
    }
}

/// The serializer thread count of a write that was not told one: the machine's
/// parallelism, unless `RAYON_NUM_THREADS` names a positive number (the stress
/// harness runs its children with it set to 2), which then bounds it as it
/// bounds the extraction pass.
///
/// Touches no rayon API. Asking rayon for its thread count builds its global
/// pool, and in a process where the OS will not start a thread that is a panic
/// inside rayon, not a refusal the write could take inline.
#[cfg(feature = "parse")]
fn default_payload_threads() -> usize {
    std::env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|threads| *threads > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
        })
}

/// The documents of one extraction, as the generation stores them.
///
/// `for_durable_store` is a full clone plus the secret-value withholding, so
/// this allocates one extraction's worth of memory per call: bounded by the
/// number of threads serializing, not by the window. Takes no lock.
#[cfg(feature = "parse")]
pub(crate) fn serialize_payload(extraction: &Extraction) -> Result<PayloadJson> {
    let parse_outcome = serde_json::to_string(&extraction.parse_outcome).map_err(|error| {
        refusal(format!(
            "parse outcome serialization failed for {}: {error}",
            extraction.file_path
        ))
    })?;
    let engine = serde_json::to_string(&extraction.engine).map_err(|error| {
        refusal(format!(
            "extraction engine serialization failed for {}: {error}",
            extraction.file_path
        ))
    })?;
    let mut durable_extraction = extraction.for_durable_store();
    durable_extraction.source_code = None;
    let extraction_json = serde_json::to_string(&durable_extraction).map_err(|error| {
        refusal(format!(
            "extraction serialization failed for {}: {error}",
            extraction.file_path
        ))
    })?;
    let entry_wiring = entry_wiring_json(&durable_extraction.wiring)?;
    let route_sites = extraction
        .source_code
        .as_deref()
        .map(devmap_extract::route_sites::scan_source);
    let mut payload = PayloadJson::new(parse_outcome, engine, &extraction_json, entry_wiring)?;
    payload.route_sites = route_sites;
    Ok(payload)
}

/// Runs `serialize` on `extraction`, turning a panic into the extraction's
/// error.
///
/// Left to unwind, a panic would cross the connection guard the write holds,
/// which poisons the store's mutex and refuses every later write of the
/// process; caught, it is an ordinary failed write that rolls its transaction
/// back and names the file. Catching per extraction rather than per window is
/// also what keeps the error deterministic: the first failing extraction in
/// iteration order is reported, not whichever panic happened to arrive first.
///
/// The payload is read for its message inside the catch and then **leaked**
/// with `mem::forget`, never dropped. A payload is arbitrary user code
/// (`panic_any`), and one whose `Drop` panics would, dropped here, unwind out of
/// the catch it was caught by. Leaking the few bytes of a panic that is
/// already a bug is the price of no foreign `Drop` ever running on this path.
#[cfg(feature = "parse")]
fn serialize_guarded(serialize: PayloadSerializer, extraction: &Extraction) -> Result<PayloadJson> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| serialize(extraction))) {
        Ok(outcome) => outcome,
        Err(payload) => {
            let reason = payload
                .downcast_ref::<&str>()
                .map(|message| (*message).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a non-string panic payload".to_string());
            std::mem::forget(payload);
            Err(refusal(format!(
                "payload serialization panicked for {}: {reason}",
                extraction.file_path
            )))
        }
    }
}

/// Drops `value` without letting its `Drop` unwind into the caller.
///
/// A serializer's outcome is foreign code too: an `Err` carries a boxed error
/// of any type, whose `Drop` can panic. The write drops the outcomes it never
/// consumed -- those after the first failure -- on the writing thread, while it
/// holds the connection guard, and an unwind from there poisons the store. The
/// drop is caught; if it panics, whatever the value had not yet released is
/// leaked and so is the panic payload, which is never dropped either.
#[cfg(feature = "parse")]
fn discard<T>(value: T) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        drop(value);
    })) {
        std::mem::forget(payload);
    }
}

/// One extraction to serialize, numbered by its place in the fresh list.
#[cfg(feature = "parse")]
pub(super) type PayloadJob<'e> = (usize, &'e Extraction);

/// A serialized extraction, with the number of the job it answers.
#[cfg(feature = "parse")]
pub(super) type PayloadDone = (usize, Result<PayloadJson>);

/// What a serializer thread does for as long as the write keeps the job channel
/// open: take the next job, serialize it, report it.
///
/// The thread runs nothing but [`serialize_guarded`]. It takes no store lock
/// and no work-stealing scheduler is involved, which is the whole reason these
/// are `std` threads and not a rayon pool: see
/// [`Store::save_generation_tuned`].
#[cfg(feature = "parse")]
fn payload_worker(
    jobs: &Mutex<mpsc::Receiver<PayloadJob<'_>>>,
    done: mpsc::Sender<PayloadDone>,
    serialize: PayloadSerializer,
) {
    loop {
        // The guard is held across the blocking `recv`, so idle workers queue on
        // the mutex and the one holding it queues on the channel; it is released
        // before the job runs.
        let next = jobs.lock().unwrap_or_else(PoisonError::into_inner).recv();
        let Ok((index, extraction)) = next else {
            return;
        };
        if done
            .send((index, serialize_guarded(serialize, extraction)))
            .is_err()
        {
            return;
        }
    }
}

/// Where the inserting thread gets each extraction's documents, in order.
#[cfg(feature = "parse")]
pub(super) enum PayloadFeed<'a, 'e> {
    /// No serializer threads: each extraction is serialized on the writing
    /// thread when its turn comes, holding one payload at a time.
    Inline {
        serialize: PayloadSerializer,
        fresh: &'a [&'e Extraction],
    },
    Windowed(PayloadWindow<'a, 'e>),
}

/// The in-order sliding window over the serializer threads.
///
/// The writing thread hands extractions out in iteration order, ahead of the
/// one it is about to insert, while two things hold: fewer than `window` have
/// been handed out and not yet inserted, and the documents that have come back
/// and not yet been inserted are within `budget` actual bytes. Results arrive
/// in any order and wait in `arrived`, keyed by their number; the head is taken
/// the moment it is there. Nothing is ever inserted out of order, and the
/// first failure in iteration order is the one the write reports, because a
/// failure is consumed when the insert loop reaches it and not before.
#[cfg(feature = "parse")]
pub(super) struct PayloadWindow<'a, 'e> {
    pub(super) jobs: &'a mpsc::Sender<PayloadJob<'e>>,
    pub(super) done: &'a mpsc::Receiver<PayloadDone>,
    pub(super) fresh: &'a [&'e Extraction],
    pub(super) window: usize,
    pub(super) budget: usize,
    pub(super) next_dispatch: usize,
    pub(super) held_bytes: usize,
    pub(super) arrived: BTreeMap<usize, Result<PayloadJson>>,
}

#[cfg(feature = "parse")]
impl PayloadFeed<'_, '_> {
    /// The documents of extraction `index`, waiting for them if they are not in
    /// yet. Asked for each index in turn from zero. The outer error is the
    /// threads having stopped; the inner one is the extraction's own.
    pub(super) fn take(&mut self, index: usize) -> Result<Result<PayloadJson>> {
        const STOPPED: &str = "payload serializer threads stopped before returning every document";
        match self {
            Self::Inline { serialize, fresh } => match fresh.get(index) {
                Some(extraction) => Ok(serialize_guarded(*serialize, extraction)),
                None => Err(refusal(STOPPED)),
            },
            Self::Windowed(window) => {
                // Everything that has already come back is taken in first, in
                // whatever order, so the budget is counted over every finished
                // document waiting to be inserted and not only those read while
                // looking for the head. What is not counted is what is still
                // being serialized, which is at most the window.
                while let Ok((arrived, outcome)) = window.done.try_recv() {
                    window.held_bytes = window.held_bytes.saturating_add(json_bytes(&outcome));
                    window.arrived.insert(arrived, outcome);
                }
                // Progress is guaranteed: with nothing held the budget test
                // passes, and with something held the head is among what is
                // outstanding, so the wait below ends.
                while window.next_dispatch < window.fresh.len()
                    && window.next_dispatch.saturating_sub(index) < window.window
                    && window.held_bytes <= window.budget
                {
                    window
                        .jobs
                        .send((window.next_dispatch, window.fresh[window.next_dispatch]))
                        .map_err(|_| refusal(STOPPED))?;
                    window.next_dispatch += 1;
                }
                while !window.arrived.contains_key(&index) {
                    let (arrived, outcome) = window.done.recv().map_err(|_| refusal(STOPPED))?;
                    window.held_bytes = window.held_bytes.saturating_add(json_bytes(&outcome));
                    window.arrived.insert(arrived, outcome);
                }
                let outcome = window
                    .arrived
                    .remove(&index)
                    .ok_or_else(|| refusal(STOPPED))?;
                window.held_bytes = window.held_bytes.saturating_sub(json_bytes(&outcome));
                Ok(outcome)
            }
        }
    }

    /// Drops the results that came back and were never inserted, each on its
    /// own guarded drop.
    fn discard_arrived(&mut self) {
        if let Self::Windowed(window) = self {
            for (_, outcome) in std::mem::take(&mut window.arrived) {
                discard(outcome);
            }
        }
    }
}

impl Store {
    /// The id of the stored payload with this identity, inserting it if new.
    ///
    /// Keyed by the **file**, the four fields the extraction cache keys on, and
    /// the [`payload_digest`] of the documents being stored.
    ///
    /// `file_id` is in the key and must be: a payload is a serialized
    /// `Extraction`, which carries its own `file_path`, so content-addressing
    /// alone collapses two byte-identical files into one payload and makes both
    /// report the same path. A symlink and its target are byte-identical by
    /// construction, and the end-to-end symlink test caught exactly that on the
    /// first run.
    ///
    /// The digest is in the key and must be: the other five fields name the
    /// file and the extractor's *version strings*, not what the extractor made
    /// of it. A different binary at the same version, or a wall-clock budget
    /// refusal of bytes that parse, produces other documents and so other
    /// derived rows for one key. Reusing the stored row then keeps rows the
    /// extraction in hand does not have, and rewriting it in place changes what
    /// every retained generation naming it reads. A different output is a
    /// different payload instead: the older generations keep theirs, the new
    /// one gets its own, and [`PayloadState::Reused`] means the stored row is
    /// byte-for-byte this extraction. This also retired the in-place
    /// replacement of a budget refusal by its recovery that an earlier form of
    /// this function declared as an interim: a refusal is another output, so it
    /// is another payload, with no exception to retained-generation
    /// immutability left.
    ///
    /// What B3 deduplicates is the same file, unchanged, across generations --
    /// 1,530 of the 1,530 duplicate rows measured on this repository -- and the
    /// same extractor produces the same documents for the same bytes, so
    /// nothing real is lost by widening the key.
    ///
    /// SELECT-then-INSERT rather than an upsert because the unique index is on
    /// COALESCE expressions — `grammar_version` and `analyzer_version` are
    /// nullable and SQLite treats NULLs as distinct inside a UNIQUE index, so a
    /// plain constraint would let identical NULL-version payloads both insert.
    /// The probe uses the same expressions the index does. Safe without a
    /// retry loop: every caller holds the generation write transaction, and the
    /// store has one writer.
    #[cfg(feature = "parse")]
    fn ensure_payload_id(
        tx: &Connection,
        payload: StoredPayload<'_>,
    ) -> Result<(i64, PayloadState)> {
        let StoredPayload {
            file_id,
            content_hash,
            language,
            grammar_version,
            analyzer_version,
            parse_outcome_json,
            engine_json,
            extraction_frame,
            entry_wiring_json,
            payload_digest,
            route_sites_bytes,
        } = payload;
        if let Some(id) = tx
            .prepare_cached(
                "SELECT payload_id FROM file_payloads
                  WHERE file_id = ?1 AND content_hash = ?2 AND language = ?3
                    AND COALESCE(grammar_version, '') = ?4
                    AND COALESCE(analyzer_version, '') = ?5
                    AND payload_digest = ?6",
            )?
            .query_row(
                params![
                    file_id,
                    content_hash,
                    language,
                    grammar_version,
                    analyzer_version,
                    payload_digest
                ],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok((id, PayloadState::Reused));
        }
        tx.prepare_cached(
            "INSERT INTO file_payloads
             (file_id, content_hash, language, grammar_version, analyzer_version,
              parse_outcome_json, engine_json, extraction_json, payload_digest,
              entry_wiring_json, route_sites_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?
        .execute(params![
            file_id,
            content_hash,
            language,
            grammar_version,
            analyzer_version,
            parse_outcome_json,
            engine_json,
            extraction_frame,
            payload_digest,
            entry_wiring_json,
            route_sites_bytes
        ])?;
        Ok((tx.last_insert_rowid(), PayloadState::New))
    }

    /// Replaces every value a secret file holds in the store, in every
    /// retained generation and in every stored payload, with the withheld
    /// marker.
    ///
    /// Extraction already withholds a secret file's values, so a store built
    /// from scratch never holds one. This is for the rows that did not come
    /// from that extraction: a previous generation's rows carried forward for
    /// an unchanged file, a cache row served back, and the generations a store
    /// written before the rule still retains — which is the store `devmap`
    /// copies between worktrees. Asked once per build, inside its write
    /// transaction, so no committed generation holds a secret file's value.
    ///
    /// Inserted then deleted rather than updated in place: `value` is in the
    /// key, and two values at one site collapse to one marker row.
    #[cfg(feature = "parse")]
    fn scrub_secret_values(tx: &Connection) -> Result<()> {
        use devmap_extract::secret::{
            is_secret_path, withhold_secret_values_json, WITHHELD_LITERAL_VALUE,
        };
        let secret_ids: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, path FROM paths")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, path) = row?;
                if is_secret_path(&path) {
                    ids.push((id, path));
                }
            }
            ids
        };
        // Every payload of a secret file, retained or not yet pruned: a
        // payload is the only place a literal lives, so there is no per-
        // generation copy to reach separately.
        let mut withhold = tx.prepare(
            "INSERT OR IGNORE INTO payload_literals
                (payload_id, line, span_start, value, qualified_name, symbol_name)
             SELECT payload_id, line, span_start, ?2, qualified_name, symbol_name
               FROM payload_literals
              WHERE payload_id IN (SELECT payload_id FROM file_payloads WHERE file_id = ?1)
                AND value <> ?2",
        )?;
        let mut drop_values = tx.prepare(
            "DELETE FROM payload_literals
              WHERE payload_id IN (SELECT payload_id FROM file_payloads WHERE file_id = ?1)
                AND value <> ?2",
        )?;
        let mut payloads =
            tx.prepare("SELECT payload_id, extraction_json FROM file_payloads WHERE file_id = ?1")?;
        let mut rewrite = tx.prepare(
            "UPDATE file_payloads SET extraction_json = ?2, entry_wiring_json = ?3
              WHERE payload_id = ?1",
        )?;
        let has_ask_body_fts = Self::has_ask_body_fts(tx)?;
        let mut drop_body_fts = if has_ask_body_fts {
            Some(tx.prepare("DELETE FROM ask_body_fts WHERE rowid >= ?1 AND rowid < ?2")?)
        } else {
            None
        };
        for (id, path) in secret_ids {
            withhold.execute(params![id, WITHHELD_LITERAL_VALUE])?;
            drop_values.execute(params![id, WITHHELD_LITERAL_VALUE])?;
            let rows = payloads
                .query_map(params![id], |row| {
                    let payload_id: i64 = row.get(0)?;
                    let json = decode_value(row.get_ref(1)?, &path)?.into_owned();
                    Ok((payload_id, json))
                })?
                .collect::<Result<Vec<_>>>()?;
            for (payload_id, json) in rows {
                if let Some(ref mut stmt) = drop_body_fts {
                    let low = payload_id << crate::schema::NODE_ORD_BITS;
                    let high = low + i64::from(crate::schema::MAX_NODES_PER_PAYLOAD);
                    stmt.execute(params![low, high])?;
                }
                let mut payload: serde_json::Value =
                    serde_json::from_str(&json).map_err(|error| {
                        refusal(format!(
                            "stored extraction payload {payload_id} for {path} is invalid: {error}"
                        ))
                    })?;
                if withhold_secret_values_json(&path, &mut payload) {
                    // Withholding changes values, never the structure the
                    // entry wiring is read from, but it is derived from the
                    // document that is stored, not assumed equal to it.
                    let rewritten = payload.to_string();
                    let entries = entry_wiring_of_document(&rewritten, &path)?;
                    rewrite.execute(params![
                        payload_id,
                        compress_document(&rewritten)?,
                        entries
                    ])?;
                }
            }
        }
        Ok(())
    }

    /// Writes the symbols, full-text entries and literals of a payload.
    ///
    /// Called for every extraction that reaches a payload row. A
    /// [`PayloadState::Reused`] row is identified by the digest of this
    /// extraction's own documents, so the rows it holds are the rows this
    /// extraction would produce, and the whole point of v28 is not producing
    /// them again.
    ///
    /// The one check a reused row gets is its symbol count, and what it guards
    /// is the store rather than the extraction: a payload with its rows missing
    /// (one a v27 store held that no retained generation named, so the
    /// migration had no rows to give it; a damaged file) would otherwise make
    /// the file vanish from the generation that reuses it. A count that
    /// disagrees rewrites the rows from the extraction in hand, which equals
    /// the one the payload was made from.
    #[cfg(feature = "parse")]
    fn write_payload_route_sites(
        tx: &Connection,
        payload_id: i64,
        scanned: &devmap_extract::route_sites::ScannedRouteSites,
    ) -> Result<()> {
        let mut insert = tx.prepare_cached(
            "INSERT INTO payload_route_sites
                (payload_id, ord_in_file, line, url, verb, response_var,
                 keys_json, unreadable_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for (ord_in_file, site) in scanned.rows.iter().enumerate() {
            let keys_json = serde_json::to_string(&site.accessed_keys)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
            insert.execute(params![
                payload_id,
                ord_in_file as i64,
                i64::try_from(site.line).unwrap_or(i64::MAX),
                site.url,
                site.verb,
                site.response_var,
                keys_json,
                i64::try_from(site.unreadable_count).unwrap_or(i64::MAX),
            ])?;
        }
        Ok(())
    }

    #[cfg(feature = "parse")]
    fn write_payload_rows(
        tx: &Connection,
        payload_id: i64,
        state: PayloadState,
        extraction: &Extraction,
        route_sites: Option<&devmap_extract::route_sites::ScannedRouteSites>,
        spilled: Option<&crate::reuse_cache::SpilledFilePayload>,
        spent: &mut WriteBreakdown,
    ) -> Result<()> {
        let clone_blocks_slice: &[devmap_extract::model::ExtractedCloneBlock] = spilled
            .map(|s| s.clone_blocks.as_slice())
            .unwrap_or(extraction.clone_blocks.as_slice());
        let literals_slice: &[devmap_extract::model::ExtractedLiteral] = spilled
            .map(|s| s.literals.as_slice())
            .unwrap_or(extraction.literals.as_slice());
        if state == PayloadState::Reused {
            let stored_nodes: i64 = tx
                .prepare_cached("SELECT COUNT(*) FROM payload_nodes WHERE payload_id = ?1")?
                .query_row(params![payload_id], |row| row.get(0))?;
            let stored_routes: i64 = tx
                .prepare_cached("SELECT COUNT(*) FROM payload_routes WHERE payload_id = ?1")?
                .query_row(params![payload_id], |row| row.get(0))?;
            let stored_blocks: i64 = tx
                .prepare_cached("SELECT COUNT(*) FROM payload_clone_blocks WHERE payload_id = ?1")?
                .query_row(params![payload_id], |row| row.get(0))?;
            if usize::try_from(stored_nodes).ok() == Some(extraction.symbols.len())
                && usize::try_from(stored_routes).ok() == Some(extraction.routes.len())
                && usize::try_from(stored_blocks).ok() == Some(clone_blocks_slice.len())
            {
                if let Some(scanned) = route_sites {
                    let stored_bytes: Option<i64> = tx
                        .prepare_cached(
                            "SELECT route_sites_bytes FROM file_payloads WHERE payload_id = ?1",
                        )?
                        .query_row(params![payload_id], |row| row.get(0))?;
                    let stored_sites: i64 = tx
                        .prepare_cached(
                            "SELECT COUNT(*) FROM payload_route_sites WHERE payload_id = ?1",
                        )?
                        .query_row(params![payload_id], |row| row.get(0))?;
                    let expected_bytes = i64::try_from(scanned.source_bytes).unwrap_or(i64::MAX);
                    if stored_bytes != Some(expected_bytes)
                        || usize::try_from(stored_sites).ok() != Some(scanned.rows.len())
                    {
                        tx.prepare_cached("DELETE FROM payload_route_sites WHERE payload_id = ?1")?
                            .execute(params![payload_id])?;
                        Self::write_payload_route_sites(tx, payload_id, scanned)?;
                        tx.prepare_cached(
                            "UPDATE file_payloads SET route_sites_bytes = ?2 WHERE payload_id = ?1",
                        )?
                        .execute(params![payload_id, expected_bytes])?;
                    }
                }
                return Ok(());
            }
            Self::delete_payload_rows(tx, payload_id)?;
            if let Some(scanned) = route_sites {
                let expected_bytes = i64::try_from(scanned.source_bytes).unwrap_or(i64::MAX);
                tx.prepare_cached(
                    "UPDATE file_payloads SET route_sites_bytes = ?2 WHERE payload_id = ?1",
                )?
                .execute(params![payload_id, expected_bytes])?;
            }
        }
        let encode_sketch =
            |sketch: Option<[u32; devmap_extract::model::SHINGLE_SKETCH_LEN]>| -> Option<Vec<u8>> {
                sketch.map(|vals| {
                    let mut buf = Vec::with_capacity(vals.len() * 4);
                    for v in vals {
                        buf.extend_from_slice(&v.to_le_bytes());
                    }
                    buf
                })
            };
        let mut fts_chunk: Vec<(i64, &str, &str)> = Vec::with_capacity(FTS_CHUNK_SIZE);
        let mut ask_fts_chunk: Vec<(i64, String, String, String)> =
            Vec::with_capacity(FTS_CHUNK_SIZE);
        let mut ask_body_fts_chunk: Vec<(i64, String)> = Vec::with_capacity(FTS_CHUNK_SIZE);
        let source_code = spilled
            .map(|s| s.source_code.as_deref())
            .unwrap_or(extraction.source_code.as_deref());
        let is_secret_file = devmap_extract::secret::is_secret_path(&extraction.file_path);
        let has_non_file_symbols = extraction
            .symbols
            .iter()
            .any(|s| s.kind != devmap_extract::model::SymbolKind::File);
        for (ord_in_file, sym) in extraction.symbols.iter().enumerate() {
            let fts_rowid = Self::fts_rowid(payload_id, ord_in_file)?;
            {
                let _charge = charge(&mut spent.nodes);
                let sketch_blob = encode_sketch(sym.body_signature.and_then(|s| s.sketch));
                tx.prepare_cached(
                    "INSERT INTO payload_nodes
                        (payload_id, ord_in_file, name, qualified_name, kind, span_start,
                         span_end, is_exported, body_exact, body_structural, body_nodes, body_sketch)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?
                .execute(params![
                    payload_id,
                    ord_in_file as i64,
                    sym.name,
                    sym.qualified_name,
                    sym.kind.as_str(),
                    i64::try_from(sym.span.start_byte).map_err(|error| {
                        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                    })?,
                    i64::try_from(sym.span.end_byte).map_err(|error| {
                        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                    })?,
                    sym.is_exported as i32,
                    // SQLite integers are signed. The cast is bit-preserving
                    // and reversed on read, so the stored value round-trips
                    // even though half the hash space reads back negative.
                    sym.body_signature.map(|s| s.exact as i64),
                    sym.body_signature.map(|s| s.structural as i64),
                    sym.body_signature.map(|s| i64::from(s.nodes)),
                    sketch_blob,
                ])?;
            }
            fts_chunk.push((fts_rowid, sym.name.as_str(), sym.qualified_name.as_str()));
            let ask_name = crate::ask_fts::tokenize_for_fts(&sym.name, None);
            let ask_qname = crate::ask_fts::tokenize_for_fts(&sym.qualified_name, None);
            let ask_doc = sym
                .docstring
                .as_deref()
                .map(|doc| {
                    crate::ask_fts::tokenize_for_fts(
                        doc,
                        Some(crate::ask_fts::MAX_ASK_FTS_DOCSTRING_TOKENS),
                    )
                })
                .unwrap_or_default();
            ask_fts_chunk.push((fts_rowid, ask_name, ask_qname, ask_doc));
            if !is_secret_file {
                let ask_body = if sym.kind == devmap_extract::model::SymbolKind::File
                    && has_non_file_symbols
                {
                    String::new()
                } else {
                    source_code
                        .map(|src| {
                            crate::ask_fts::extract_symbol_body_tokens(
                                src,
                                sym.span.start_byte,
                                sym.span.end_byte,
                            )
                        })
                        .unwrap_or_default()
                };
                ask_body_fts_chunk.push((fts_rowid, ask_body));
            }
            if fts_chunk.len() == FTS_CHUNK_SIZE {
                let _charge = charge(&mut spent.fts);
                let mut params_vec: Vec<&dyn ToSql> = Vec::with_capacity(FTS_CHUNK_SIZE * 4);
                for item in &fts_chunk {
                    params_vec.push(&item.0);
                    params_vec.push(&item.1);
                    params_vec.push(&item.2);
                    params_vec.push(&extraction.file_path);
                }
                tx.prepare_cached(FTS_50_SQL)?
                    .execute(params_from_iter(params_vec.iter()))?;
                fts_chunk.clear();

                let mut ask_params: Vec<&dyn ToSql> = Vec::with_capacity(FTS_CHUNK_SIZE * 4);
                for item in &ask_fts_chunk {
                    ask_params.push(&item.0);
                    ask_params.push(&item.1);
                    ask_params.push(&item.2);
                    ask_params.push(&item.3);
                }
                tx.prepare_cached(ASK_FTS_50_SQL)?
                    .execute(params_from_iter(ask_params.iter()))?;
                ask_fts_chunk.clear();

                if ask_body_fts_chunk.len() == FTS_CHUNK_SIZE {
                    let mut ask_body_params: Vec<&dyn ToSql> =
                        Vec::with_capacity(FTS_CHUNK_SIZE * 2);
                    for item in &ask_body_fts_chunk {
                        ask_body_params.push(&item.0);
                        ask_body_params.push(&item.1);
                    }
                    tx.prepare_cached(ASK_BODY_FTS_50_SQL)?
                        .execute(params_from_iter(ask_body_params.iter()))?;
                    ask_body_fts_chunk.clear();
                }
            }
        }
        if !fts_chunk.is_empty() {
            let _charge = charge(&mut spent.fts);
            let mut single_stmt = tx.prepare_cached(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (rowid, name, qname) in fts_chunk.drain(..) {
                single_stmt.execute(params![rowid, name, qname, extraction.file_path])?;
            }
            let mut single_ask_stmt = tx.prepare_cached(
                "INSERT INTO ask_fts (rowid, name, qualified_name, docstring)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (rowid, name, qname, doc) in ask_fts_chunk.drain(..) {
                single_ask_stmt.execute(params![rowid, name, qname, doc])?;
            }
            if !ask_body_fts_chunk.is_empty() {
                let mut single_ask_body_stmt = tx.prepare_cached(
                    "INSERT INTO ask_body_fts (rowid, body)
                     VALUES (?1, ?2)",
                )?;
                for (rowid, body) in ask_body_fts_chunk.drain(..) {
                    single_ask_body_stmt.execute(params![rowid, body])?;
                }
            }
        }
        if !clone_blocks_slice.is_empty() {
            let _charge = charge(&mut spent.nodes);
            let mut block_stmt = tx.prepare_cached(
                "INSERT INTO payload_clone_blocks
                    (payload_id, ord_in_file, owner_name, owner_qualified_name, block_kind,
                     span_start, span_end, body_exact, body_structural, body_nodes, body_sketch)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for (ord_in_file, block) in clone_blocks_slice.iter().enumerate() {
                let sketch_blob = encode_sketch(block.sketch);
                block_stmt.execute(params![
                    payload_id,
                    ord_in_file as i64,
                    block.owner_name,
                    block.owner_qualified_name,
                    block.block_kind,
                    i64::try_from(block.span.start_byte).map_err(|error| {
                        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                    })?,
                    i64::try_from(block.span.end_byte).map_err(|error| {
                        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                    })?,
                    block.exact as i64,
                    block.structural as i64,
                    i64::from(block.nodes),
                    sketch_blob,
                ])?;
            }
        }
        let _charge = charge(&mut spent.literals);
        for lit in literals_slice {
            if lit.value.is_empty() || lit.value.as_bytes().contains(&0) {
                continue;
            }
            tx.prepare_cached(LITERAL_INSERT_SQL)?.execute(params![
                payload_id,
                i64::from(lit.line),
                i64::try_from(lit.start_byte).unwrap_or(i64::MAX),
                lit.value,
                lit.enclosing_qualified_name,
                lit.enclosing_name,
            ])?;
        }
        for (ord_in_file, route) in extraction.routes.iter().enumerate() {
            let node_id = route.node_id(&extraction.file_path);
            let middleware_json = super::serialize_route_middleware(route.middleware.as_deref())?;
            tx.prepare_cached(
                "INSERT INTO payload_routes
                    (payload_id, ord_in_file, node_id, path_pattern, http_method,
                     framework, span_start, span_end, middleware_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?
            .execute(params![
                payload_id,
                ord_in_file as i64,
                node_id,
                route.path_pattern,
                route.http_method,
                route.framework,
                i64::try_from(route.span.start_byte).map_err(|error| {
                    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                })?,
                i64::try_from(route.span.end_byte).map_err(|error| {
                    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                })?,
                middleware_json,
            ])?;
        }
        if let Some(scanned) = route_sites {
            Self::write_payload_route_sites(tx, payload_id, scanned)?;
        }
        Ok(())
    }

    /// Writes a generation.
    ///
    /// Gated on `parse` by scope, not by need: a build without grammars answers
    /// questions about a persisted map and never builds one, so it does not
    /// link the write path. Nothing here calls a grammar. The identity each
    /// payload is stamped with comes from
    /// `devmap_extract::cache::current_payload_identity`, which answers in both
    /// configurations, and with these gates and the `CacheKey` constructors' gate
    /// removed the store compiles feature-off without a warning (checked
    /// 2026-10-06). Ungating is therefore a decision about what an
    /// embedder links, and it should come with a feature-off test that writes a
    /// generation, not just with the gates removed.
    #[cfg(feature = "parse")]
    pub fn save_generation(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
    ) -> Result<u32> {
        self.save_generation_with_opts(
            extractions,
            resolution,
            analysis,
            GenerationWriteOpts::default(),
        )
    }

    /// Differential membership write with deletion reconciliation (B3 + N2).
    ///
    /// Steps:
    /// 1. Carry forward prior-generation rows whose source file is not in affected∪deleted
    /// 2. Insert freshly resolved rows for affected (from `extractions`)
    /// 3. Deleted paths contribute zero rows (explicit absence — N2)
    #[cfg(feature = "parse")]
    pub fn save_generation_with_opts(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
    ) -> Result<u32> {
        self.save_generation_with_metadata(extractions, resolution, analysis, opts, "unknown")
    }

    #[cfg(feature = "parse")]
    pub fn save_generation_with_metadata(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        head_sha: &str,
    ) -> Result<u32> {
        self.save_generation_timed(extractions, resolution, analysis, opts, head_sha)
            .map(|(gen_id, _)| gen_id)
    }

    /// [`save_generation_with_metadata`](Self::save_generation_with_metadata),
    /// and what the write spent on each relation.
    ///
    /// The split lives here rather than in a profiler beside the store because
    /// two of the relations cannot be separated from outside: the node and
    /// full-text writes are one interleaved loop, an FTS rowid being derived
    /// from the node ordinal the loop just produced. See [`WriteBreakdown`] for
    /// what the numbers do and do not account for.
    ///
    /// Every existing caller keeps the `u32` it had; the breakdown is a second
    /// return value on a second entry point, so the sixty-odd call sites of
    /// `save_generation*` are untouched by a change none of them asked for.
    #[cfg(feature = "parse")]
    pub fn save_generation_timed(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        head_sha: &str,
    ) -> Result<(u32, WriteBreakdown)> {
        self.save_generation_tuned(
            extractions,
            resolution,
            analysis,
            opts,
            head_sha,
            &PayloadTuning::default(),
        )
    }

    /// [`Self::save_generation_timed`] that also records the corpus-policy
    /// rule-set stamp and any [`crate::GAP_EXCLUDED_BY_POLICY`] inventory rows.
    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    pub fn save_generation_timed_with_policy(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        head_sha: &str,
        excluded_by_policy: Option<&[crate::DiscoveryRefusal]>,
        policy_rule_set: Option<&str>,
    ) -> Result<(u32, WriteBreakdown)> {
        self.save_generation_tuned_with_policy_view(
            extractions,
            resolution,
            analysis,
            opts,
            GenerationSidecars::default(),
            head_sha,
            &PayloadTuning::default(),
            excluded_by_policy,
            policy_rule_set,
            None,
        )
    }

    /// [`Self::save_generation_timed_with_policy`] with optional temporary
    /// sidecars streamed directly into SQLite during Stage 4 persistence.
    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    pub fn save_generation_timed_with_policy_and_sidecars(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        sidecars: GenerationSidecars,
        head_sha: &str,
        excluded_by_policy: Option<&[crate::DiscoveryRefusal]>,
        policy_rule_set: Option<&str>,
    ) -> Result<(u32, WriteBreakdown)> {
        self.save_generation_tuned_with_policy(
            extractions,
            resolution,
            analysis,
            opts,
            sidecars,
            head_sha,
            &PayloadTuning::default(),
            excluded_by_policy,
            policy_rule_set,
        )
    }

    /// [`ResolutionView`]-generic variant of [`Self::save_generation_timed_with_policy`],
    /// allowing interned resolution results to persist without materializing
    /// owned `String` copies of every edge and unresolved call.
    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    pub fn save_generation_view_with_policy<R: ResolutionView + Sync>(
        &self,
        extractions: &[Extraction],
        resolution: &R,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        head_sha: &str,
        excluded_by_policy: Option<&[crate::DiscoveryRefusal]>,
        policy_rule_set: Option<&str>,
    ) -> Result<(u32, WriteBreakdown)> {
        self.save_generation_tuned_with_policy_view(
            extractions,
            resolution,
            analysis,
            opts,
            GenerationSidecars::default(),
            head_sha,
            &PayloadTuning::default(),
            excluded_by_policy,
            policy_rule_set,
            None,
        )
    }

    /// Staged variant of [`Self::save_generation_view_with_policy`] that
    /// streams `file_payloads`, `payload_nodes`, `nodes_fts`, `ask_fts`,
    /// `ask_body_fts`, `payload_clone_blocks`, `payload_literals`,
    /// `payload_routes`, and `payload_route_sites` sequentially out of a
    /// [`crate::payload_stage::PayloadStagingDb`] while `extractions` holds
    /// only lightweight liveness projections.
    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    pub fn save_generation_staged_with_policy<R: ResolutionView + Sync>(
        &self,
        extractions: &[Extraction],
        resolution: &R,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        head_sha: &str,
        excluded_by_policy: Option<&[crate::DiscoveryRefusal]>,
        policy_rule_set: Option<&str>,
        staged: &crate::payload_stage::PayloadStagingDb,
    ) -> Result<(u32, WriteBreakdown)> {
        self.save_generation_tuned_with_policy_view(
            extractions,
            resolution,
            analysis,
            opts,
            GenerationSidecars::default(),
            head_sha,
            &PayloadTuning::default(),
            excluded_by_policy,
            policy_rule_set,
            Some(staged),
        )
    }

    /// [`save_generation_timed`](Self::save_generation_timed) with the payload
    /// serialization's thread count, byte budget and serializer named by the
    /// caller. The only caller that names anything but the defaults is a test:
    /// the writes it compares must differ in thread count and window and
    /// nothing else, and a serializer that fails or panics is not reachable
    /// through the public entry points.
    ///
    /// # Fresh payloads are serialized ahead of their inserts, in a window
    ///
    /// Every extraction that is neither carried nor deleted gets a fresh
    /// `file_payloads` row holding three JSON documents: the parse outcome, the
    /// engine and the durable extraction. Producing them is a
    /// pure function of one extraction -- `for_durable_store` clones it, so
    /// nothing is shared -- and on a cold build of this repository's `rust/`
    /// (1,052 files) it was 0.62 s of a 1.70 s write, serial, with the writer
    /// lock held. The inserts that consume the documents are a different cost:
    /// SQLite has one writer, so they stay on this thread, in order.
    ///
    /// **No foreign work while the connection is held.** The write holds the
    /// store's connection mutex from the opening of its transaction to its
    /// commit, and the mutex is not reentrant. A thread that waited for its
    /// documents on a work-stealing pool would, while it waited, run whatever
    /// the pool had queued, and a queued job that locks this mutex -- the
    /// extraction pass's cache lookups do, on rayon's global pool -- then
    /// blocks on a holder that is waiting for it. A private pool does not cure
    /// that: a write issued from inside another pool's worker steals from that
    /// pool while it waits. So the serialization does not use rayon. The write
    /// starts `tuning.threads` scoped `std` threads **once**, before its first
    /// insert (none when there are fewer than two extractions or one thread,
    /// and the writing thread then serializes each extraction in its turn),
    /// hands them extractions over a channel and waits for the documents on a
    /// channel. A scoped thread runs only the job it was handed; it does no
    /// stealing, and the serializer takes no lock. The waiting thread does
    /// nothing but wait, so neither deadlock can form. That is `threads` spawns
    /// on a cold build and none on a one-file edit.
    ///
    /// **The window.** The writing thread hands extractions out in iteration
    /// order, ahead of the one it is about to insert, while fewer than
    /// `PAYLOAD_WINDOW_PER_THREAD` times the threads it started are outstanding
    /// (handed out, not yet inserted) and the documents that have come back and
    /// not yet been inserted total at most `tuning.window_bytes`. Results come
    /// back in any order, wait keyed by their number, and the head is inserted
    /// the moment it is there. There is no barrier between groups: a slow
    /// extraction holds back the insert of those after it, not the serialization
    /// of the ones the window still has room for.
    ///
    /// **Ordering.** Rows are inserted in exactly the order the serial loop
    /// did, so every `payload_id`, every `generation_file_rows` row and every
    /// path id, which are all handed out by insertion order, are what they
    /// were. Nothing depends on which thread finished first.
    ///
    /// **Errors.** A serialization failure -- or a panic in the serializer,
    /// which is caught per extraction and becomes a failure naming that file --
    /// is held in the window at the failing extraction's position and returned
    /// when the insert loop reaches it. The write therefore fails at the first
    /// failing extraction in iteration order, with that extraction's message,
    /// after having attempted the inserts of every extraction before it,
    /// exactly as the serial loop did. A later extraction's failure cannot
    /// pre-empt an earlier insert's own error. On any early exit nothing more
    /// is handed out, the job channel is closed, every thread is joined, and
    /// the results that were never consumed are dropped under `catch_unwind`
    /// (an error is foreign code, and a `Drop` that panics would otherwise
    /// unwind through the connection guard and poison the store; what such a
    /// drop had not released is leaked). The error drops the transaction, which
    /// rolls the whole generation back.
    ///
    /// **Memory.** What the write holds beyond what the serial loop held is at
    /// most `window_bytes + W x one payload + threads x one extraction clone`,
    /// in actual bytes, where `W` is the window: the budget stops handing out
    /// work once the unconsumed documents pass it, the `W` extractions already
    /// outstanding may still come back, and each thread holds the
    /// `for_durable_store` copy it is serializing. The parallelism terms are
    /// inherent in doing the work in parallel; the serial loop held one
    /// payload. No estimate of a payload from its source is involved, because
    /// none held: see [`PAYLOAD_WINDOW_JSON_BYTES`].
    ///
    /// **Why inside the transaction.** For a differential write which extractions
    /// are fresh is decided by `carry`, which is read from the previous
    /// generation under the writer lock; deciding it earlier would let another
    /// process commit in between. For a full rewrite the answer is known
    /// without the store -- all of them -- but serializing them ahead of the
    /// transaction means holding every document at once, which is the memory
    /// bound this exists to keep.
    ///
    /// **The `serialize` span** is the wall time the write spent getting
    /// documents: waiting for the head of the window, serializing inline, and
    /// starting and joining the threads. It is not the CPU time spent on them,
    /// and it does not include inserts the threads ran underneath.
    #[cfg(feature = "parse")]
    pub(super) fn save_generation_tuned(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        head_sha: &str,
        tuning: &PayloadTuning,
    ) -> Result<(u32, WriteBreakdown)> {
        self.save_generation_tuned_with_policy(
            extractions,
            resolution,
            analysis,
            opts,
            GenerationSidecars::default(),
            head_sha,
            tuning,
            None,
            None,
        )
    }

    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn save_generation_tuned_with_policy(
        &self,
        extractions: &[Extraction],
        resolution: &ResolutionResult,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        sidecars: GenerationSidecars,
        head_sha: &str,
        tuning: &PayloadTuning,
        excluded_by_policy: Option<&[crate::DiscoveryRefusal]>,
        policy_rule_set: Option<&str>,
    ) -> Result<(u32, WriteBreakdown)> {
        self.save_generation_tuned_with_policy_view(
            extractions,
            resolution,
            analysis,
            opts,
            sidecars,
            head_sha,
            tuning,
            excluded_by_policy,
            policy_rule_set,
            None,
        )
    }

    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    fn save_generation_tuned_with_policy_view<R: ResolutionView + Sync>(
        &self,
        extractions: &[Extraction],
        resolution: &R,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        sidecars: GenerationSidecars,
        head_sha: &str,
        tuning: &PayloadTuning,
        excluded_by_policy: Option<&[crate::DiscoveryRefusal]>,
        policy_rule_set: Option<&str>,
        staged: Option<&crate::payload_stage::PayloadStagingDb>,
    ) -> Result<(u32, WriteBreakdown)> {
        if tuning.threads == 0 {
            return Err(refusal(
                "payload serialization needs at least one thread to serialize on",
            ));
        }
        let mut spent = WriteBreakdown::default();
        // Started before the first thing the write does, so the residual
        // `attribute_residual` computes below covers the whole call and not
        // just the part after some later landmark.
        let write_started = std::time::Instant::now();
        self.refuse_if_read_only()?;
        validate_head_sha(head_sha)?;
        let mut unique_paths = std::collections::BTreeSet::new();
        for extraction in extractions {
            if !unique_paths.insert(extraction.file_path.as_str()) {
                return Err(refusal(format!(
                    "duplicate extraction path in generation input: {}",
                    extraction.file_path
                )));
            }
        }
        // An affected path is never carried, and fresh rows are written only
        // for the extractions in hand, so an affected path that is neither in
        // the slice nor declared deleted would get no row at all: the file
        // silently absent from the generation, its symbols dropped by a write
        // that never said it was deleting them. The caller has to account for
        // every path it names — an extraction, or a deletion.
        let declared_deleted: std::collections::HashSet<&str> =
            opts.deleted_paths.iter().map(String::as_str).collect();
        let mut unaccounted = opts.affected_paths.iter().filter(|path| {
            !unique_paths.contains(path.as_str()) && !declared_deleted.contains(path.as_str())
        });
        if let Some(first) = unaccounted.next() {
            return Err(refusal(format!(
                "{} affected path(s) have neither an extraction nor a deletion in this write \
                 (for example {first}); name each affected path in the extractions or in \
                 deleted_paths, or the generation would drop it without a declared deletion",
                1 + unaccounted.count()
            )));
        }
        let mut conn = lock_conn(&self.conn)?;
        let used_memory_journal = if self.db_path.is_some() {
            let _charge = charge(&mut spent.commit);
            Self::try_enter_cold_memory_journal(&conn)?
        } else {
            false
        };
        let tx_result = self.save_generation_tx(
            &mut conn,
            extractions,
            resolution,
            analysis,
            opts,
            sidecars,
            head_sha,
            tuning,
            excluded_by_policy,
            policy_rule_set,
            &unique_paths,
            staged,
            &mut spent,
        );
        // Back to WAL whether or not the write worked, following the
        // restore-on-failure pattern in `Store::convert_page_size`.
        let restored = if used_memory_journal {
            let _charge = charge(&mut spent.commit);
            Self::enable_wal(&conn).and_then(|()| {
                // Switching from MEMORY back to WAL updates the database header
                // without opening the WAL pager handle until the next
                // transaction. Trigger a read transaction now so an immediate
                // `checkpoint_wal()` does not hit SQLITE_LOCKED on SQLite's
                // uninitialized-WAL checkpoint path.
                let _: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
                Ok(())
            })
        } else {
            Ok(())
        };
        let gen_id = tx_result?;
        restored?;
        Self::record_fts_watermark(&conn, self.db_path.as_deref(), gen_id, true)?;
        if let Ok(mut cache) = self.docstrings_cache.lock() {
            *cache = None;
        }
        spent.attribute_residual(write_started.elapsed().as_secs_f64());
        Ok((gen_id, spent))
    }

    /// Switch an empty file-backed store to `MEMORY` journal mode for its
    /// initial cold generation commit so SQLite writes pages directly to the
    /// main file once instead of double-writing through the WAL and running a
    /// synchronous auto-checkpoint on commit.
    ///
    /// Returns `Ok(true)` only when the database had zero generations and
    /// SQLite confirmed `memory` mode. Lock contention (`SQLITE_BUSY` /
    /// `SQLITE_LOCKED`) or any non-`memory` reply is treated as a no-op so the
    /// write proceeds safely in `WAL` mode.
    #[cfg(feature = "parse")]
    fn try_enter_cold_memory_journal(conn: &Connection) -> Result<bool> {
        let has_generation = conn
            .query_row("SELECT 1 FROM generations LIMIT 1", [], |_| Ok(()))
            .optional()?
            .is_some();
        if has_generation {
            return Ok(false);
        }
        match conn.query_row("PRAGMA journal_mode = MEMORY", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(mode) => Ok(mode.eq_ignore_ascii_case("memory")),
            Err(error)
                if matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    fn save_generation_tx<R: ResolutionView + Sync>(
        &self,
        conn: &mut Connection,
        extractions: &[Extraction],
        resolution: &R,
        analysis: &AnalysisSummary,
        opts: GenerationWriteOpts,
        sidecars: GenerationSidecars,
        head_sha: &str,
        tuning: &PayloadTuning,
        excluded_by_policy: Option<&[crate::DiscoveryRefusal]>,
        policy_rule_set: Option<&str>,
        unique_paths: &std::collections::BTreeSet<&str>,
        staged: Option<&crate::payload_stage::PayloadStagingDb>,
        spent: &mut WriteBreakdown,
    ) -> Result<u32> {
        let tx = conn.transaction_with_behavior(Self::GENERATION_TX_BEHAVIOR)?;
        if let Some(root) = &opts.repo_root {
            Self::bind_repo_root_in(&tx, &Self::normalized_repo_root(Path::new(root))?)?;
        }
        let repo_root: Option<String> = tx.query_row(
            "SELECT repo_root FROM pending_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?;
        // One path-id memo for the whole generation write. See
        // `ensure_path_id_cached`: the edge loop alone asks for two ids per
        // edge drawn from a file set two orders of magnitude smaller.
        let mut path_ids: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        // Keep the summary semantically complete even though dead rows also
        // have a normalized table. An authoritative-looking empty list makes
        // latest_analysis() disagree with latest_dead_symbols().
        //
        // Serialized straight from the borrow. This used to clone the summary
        // first and serialize the clone, for no reason the three readers
        // needed: the clone was only ever read — once here and twice for the
        // `dead_confident`/`dead_ambiguous` counts far below — and a summary of
        // this repository carries 4,927 dead-symbol rows, so the copy was
        // several thousand string allocations that existed to be dropped.
        //
        // Stamped with the identity of the resolver that wrote this
        // generation's edges. `analysis_json` is a free-form document, so the
        // stamp moves no table, column or schema version; readers that
        // deserialize `AnalysisSummary` ignore the extra key. Every writer of
        // a generation passes through here, so the stamp cannot be forgotten by
        // the CLI or the daemon. `latest_generation_payload_is_current` reads it.
        let analysis_json = {
            let _charge = charge(&mut spent.serialize);
            serde_json::to_string(&StampedAnalysis {
                summary: analysis,
                resolver_epoch: devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH,
            })
            .map_err(|error| refusal(format!("analysis serialization failed: {error}")))?
        };

        let prev_policy_rule_set: Option<String> = if policy_rule_set.is_none() {
            tx.query_row(
                "SELECT policy_rule_set FROM generations ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .flatten()
        } else {
            None
        };
        let effective_policy_rule_set: Option<&str> =
            policy_rule_set.or(prev_policy_rule_set.as_deref());

        tx.execute(
            "INSERT INTO generations (created_at, head_sha, analysis_json, repo_root, policy_rule_set)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now, head_sha, analysis_json, repo_root, effective_policy_rule_set],
        )?;
        let gen_id = u32::try_from(tx.last_insert_rowid()).map_err(|_| {
            refusal("generation ID space exhausted; cannot represent another generation")
        })?;
        {
            let status_json = serde_json::to_string(&analysis.status).map_err(|error| {
                refusal(format!("analysis status serialization failed: {error}"))
            })?;
            let resolution_rate_json =
                serde_json::to_string(&analysis.resolution_rate).map_err(|error| {
                    refusal(format!("resolution_rate serialization failed: {error}"))
                })?;
            tx.execute(
                "INSERT INTO generation_analysis_meta
                    (generation_id, status_json, resolver_epoch, resolution_rate_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    gen_id,
                    status_json,
                    devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH,
                    resolution_rate_json,
                ],
            )?;
        }
        Self::clear_seed_rebind_and_normalize_generations(&tx, repo_root.as_deref())?;

        let prev_gen: Option<u32> = tx
            .query_row(
                "SELECT id FROM generations WHERE id < ?1 ORDER BY id DESC LIMIT 1",
                params![gen_id],
                |row| row.get(0),
            )
            .optional()?;

        let affected: std::collections::HashSet<String> =
            opts.affected_paths.iter().cloned().collect();
        let deleted: std::collections::HashSet<String> =
            opts.deleted_paths.iter().cloned().collect();
        let full_rewrite = affected.is_empty() && deleted.is_empty();

        // Which prior rows may be reused at all.
        //
        // "Unaffected" used to be the whole test, and unaffected meant only
        // "content hash unchanged". That is not enough to make a stored payload
        // reusable: it must also have been produced by the extractor and
        // grammar this build is running. The extraction *cache* has always
        // known that — its key carries both versions — but the generation
        // carry-forward did not, so after two schema bumps DevCouncil's store
        // still held 1,152 `extract-v23` rows under a `v25` binary, and the
        // first changed build was refused by the edge/analysis equality below
        // (65,615 stored against 65,798 analysed) with no way forward but
        // deleting the database.
        //
        // Same three fields the cache keys on, asked of the same owner, so the
        // two cannot drift: content hash, grammar version, analyzer version.
        // A NULL version is a row from before those columns existed — unknown
        // identity is not a matching identity, so it is not reused.
        let current_hashes: std::collections::HashMap<&str, i64> = extractions
            .iter()
            .map(|ext| (ext.file_path.as_str(), ext.content_hash as i64))
            .collect();
        let mut carry: std::collections::HashSet<String> = std::collections::HashSet::new();
        // The same set as ids, for the membership delta below: a carried file
        // keeps its open row, and every open row not named by this set or by a
        // fresh extraction is closed.
        let mut carry_file_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut stale_identity: Vec<String> = Vec::new();
        if let Some(prev) = prev_gen {
            if !full_rewrite {
                let mut stmt = tx.prepare(
                    "SELECT p.path, f.language, f.content_hash, f.grammar_version, f.analyzer_version,
                            f.file_id
                     FROM generation_files f
                     JOIN paths p ON p.id = f.file_id
                     WHERE f.generation_id = ?1",
                )?;
                let rows = stmt.query_map(params![prev], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, u32>(5)?,
                    ))
                })?;
                for row in rows {
                    let (path, language, content_hash, grammar, analyzer, file_id) = row?;
                    if deleted.contains(&path) || affected.contains(&path) {
                        continue;
                    }
                    let (current_grammar, current_analyzer) =
                        devmap_extract::cache::current_payload_identity(&language);
                    let identity_matches = grammar.as_deref() == Some(current_grammar.as_str())
                        && analyzer.as_deref() == Some(current_analyzer.as_str());
                    // A content hash that moved without the path being declared
                    // affected means the caller's affected set is wrong; the
                    // stored payload describes different bytes either way.
                    let content_matches = current_hashes
                        .get(path.as_str())
                        .is_none_or(|hash| *hash == content_hash);
                    if identity_matches && content_matches {
                        carry_file_ids.insert(file_id);
                        carry.insert(path);
                    } else {
                        stale_identity.push(path);
                    }
                }
            }
        }
        // A stale path this write cannot replace would simply vanish from the
        // generation — the file silently absent from the map rather than out of
        // date. Refused loudly instead, naming the remedy, because the callers
        // that can rebuild it (the CLI's cold-build closure, the daemon's
        // full resync) both check the identity first and never reach here.
        let unreplaceable: Vec<&String> = stale_identity
            .iter()
            .filter(|path| !current_hashes.contains_key(path.as_str()))
            .collect();
        if !unreplaceable.is_empty() {
            return Err(refusal(format!(
                "cannot carry forward {} file(s) whose stored payload was produced by a different \
                 extractor or grammar (for example {}); rebuild this generation from a full \
                 extraction rather than a differential write",
                unreplaceable.len(),
                unreplaceable[0]
            )));
        }
        // A differential write that carries forward untouched files may pass only
        // the freshly re-extracted slice (or an empty slice on delete-only drains).
        // Deriving v36 architecture tables from that partial slice would silently
        // wipe untouched layers, subsystems, and cross-subsystem edges. Require
        // callers to supply the precomputed whole-tree architecture snapshot via
        // `GenerationWriteOpts::architecture` whenever `!full_rewrite && !carry.is_empty()`.
        if !full_rewrite && !carry.is_empty() && opts.architecture.is_none() {
            return Err(refusal(format!(
                "differential write carries forward {} untouched file(s) without a precomputed \
                 whole-tree architecture snapshot (GenerationWriteOpts::architecture is None); \
                 compute architecture with derive_generation_architecture over the full merged \
                 extractions before calling save_generation",
                carry.len()
            )));
        }

        // Membership is a validity range, so carrying a file forward is writing
        // nothing: its open row in `file_rows` already says it is a member of
        // this generation.
        //
        // What is read here is the rows open before this write, one scan of a
        // table that holds a row per file. The loop below compares each fresh
        // extraction's payload with its file's open row, and the close pass
        // after it retires every open row this generation does not keep.
        //
        // v17 made a carried file a 16-byte row instead of a payload; v28 makes
        // it no row at all. A one-file edit writes one membership row, and
        // closes one.
        let mut open_rows: std::collections::HashMap<u32, (i64, i64)> =
            std::collections::HashMap::new();
        {
            let _charge = charge(&mut spent.file_rows);
            let mut stmt = tx.prepare(
                "SELECT file_id, row_id, payload_id FROM file_rows WHERE valid_to IS NULL",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                open_rows.insert(row.get(0)?, (row.get(1)?, row.get(2)?));
            }
        }
        // Files this generation holds: the carried ones, then each fresh
        // extraction as the loop below reaches it.
        let mut member_files: std::collections::HashSet<u32> = carry_file_ids.clone();

        // The extractions that get fresh rows, in iteration order.
        //
        // Not "is it affected" but "was it carried". They differ exactly when a
        // prior payload failed the identity gate: the file is unaffected,
        // nothing was carried for it, and its fresh rows are the only ones this
        // generation will have.
        //
        // Named once and walked by both fresh-row loops below, so the payload
        // loop and the node loop cannot come to disagree about which files they
        // are writing.
        let fresh: Vec<&Extraction> = extractions
            .iter()
            .filter(|extraction| {
                !(!full_rewrite && carry.contains(&extraction.file_path))
                    && !deleted.contains(&extraction.file_path)
            })
            .collect();

        if let Some(ref spilled_sidecar) = sidecars.streamed_extraction_payloads {
            let rebuild_literals_index = {
                let _charge = charge(&mut spent.literals);
                let inserting_literals = spilled_sidecar.has_insertable_literals()
                    || fresh.iter().any(|extraction| {
                        extraction
                            .literals
                            .iter()
                            .any(|lit| !lit.value.is_empty() && !lit.value.as_bytes().contains(&0))
                    });
                if inserting_literals {
                    let literals_table_empty: bool = tx.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM payload_literals)",
                        [],
                        |row| row.get(0),
                    )?;
                    if literals_table_empty {
                        tx.prepare_cached(LITERAL_INSERT_SQL)?.discard();
                        tx.execute_batch("DROP INDEX IF EXISTS idx_payload_literals_value")?;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            let mut spilled_file = std::fs::File::open(spilled_sidecar.path()).map_err(|err| {
                refusal(format!(
                    "open Stage 1 payload sidecar {}: {err}",
                    spilled_sidecar.path().display()
                ))
            })?;
            let loop_result = std::thread::scope(|scope| -> Result<()> {
                let (pref_tx, pref_rx) =
                    mpsc::sync_channel::<Result<Option<crate::reuse_cache::SpilledFilePayload>>>(2);
                let fresh_paths: Vec<&str> =
                    fresh.iter().map(|ext| ext.file_path.as_str()).collect();
                scope.spawn(move || {
                    for path in fresh_paths {
                        let item = spilled_sidecar
                            .read_payload_for(&mut spilled_file, path)
                            .map_err(refusal);
                        if pref_tx.send(item).is_err() {
                            return;
                        }
                    }
                });
                for extraction in fresh.iter().copied() {
                    let spilled_opt = {
                        let _charge = charge(&mut spent.serialize);
                        pref_rx
                            .recv()
                            .map_err(|_| refusal("Stage 1 payload reader thread stopped early"))??
                    };
                    let (documents, spilled_ref) = if let Some(mut spilled) = spilled_opt {
                        let docs = PayloadJson {
                            parse_outcome: std::mem::take(&mut spilled.parse_outcome),
                            engine: std::mem::take(&mut spilled.engine),
                            extraction: std::mem::take(&mut spilled.extraction_frame),
                            extraction_json_bytes: spilled.extraction_json_bytes,
                            entry_wiring: std::mem::take(&mut spilled.entry_wiring),
                            digest: spilled.digest,
                            route_sites: spilled.route_sites.take(),
                        };
                        (docs, Some(spilled))
                    } else {
                        let _charge = charge(&mut spent.serialize);
                        ((tuning.serialize)(extraction)?, None)
                    };
                    let content_hash = extraction.content_hash as i64;
                    let PayloadJson {
                        parse_outcome: parse_json,
                        engine: engine_json,
                        extraction: extraction_frame,
                        extraction_json_bytes: _,
                        entry_wiring,
                        digest,
                        route_sites,
                    } = documents;
                    let route_sites_bytes = route_sites
                        .as_ref()
                        .map(|s| i64::try_from(s.source_bytes).unwrap_or(i64::MAX));
                    let file_id =
                        Self::ensure_path_id_cached(&tx, &mut path_ids, &extraction.file_path)?;
                    let identity = devmap_extract::cache::CacheKey::for_extraction(extraction);
                    let (payload_id, payload_state) = {
                        let _charge = charge(&mut spent.payloads);
                        Self::ensure_payload_id(
                            &tx,
                            StoredPayload {
                                file_id,
                                content_hash,
                                language: &extraction.language,
                                grammar_version: &identity.grammar_version,
                                analyzer_version: &identity.analyzer_version,
                                parse_outcome_json: &parse_json,
                                engine_json: &engine_json,
                                extraction_frame: &extraction_frame,
                                entry_wiring_json: &entry_wiring,
                                payload_digest: &digest,
                                route_sites_bytes,
                            },
                        )?
                    };
                    Self::write_payload_rows(
                        &tx,
                        payload_id,
                        payload_state,
                        extraction,
                        route_sites.as_ref(),
                        spilled_ref.as_ref(),
                        spent,
                    )?;
                    drop(spilled_ref);
                    {
                        let _charge = charge(&mut spent.file_rows);
                        member_files.insert(file_id);
                        match open_rows.get(&file_id) {
                            Some((_, open_payload)) if *open_payload == payload_id => {}
                            existing => {
                                if let Some((row_id, _)) = existing {
                                    tx.prepare_cached(
                                        "UPDATE file_rows SET valid_to = ?2
                                          WHERE row_id = ?1 AND valid_to IS NULL",
                                    )?
                                    .execute(params![row_id, gen_id])?;
                                }
                                tx.prepare_cached(
                                    "INSERT INTO file_rows (file_id, payload_id, valid_from)
                                     VALUES (?1, ?2, ?3)",
                                )?
                                .execute(params![file_id, payload_id, gen_id])?;
                            }
                        }
                    }
                }
                Ok(())
            });
            if rebuild_literals_index {
                let _charge = charge(&mut spent.literals);
                let _ = tx
                    .prepare_cached(LITERAL_INSERT_SQL)
                    .map(|stmt| stmt.discard());
                if loop_result.is_ok() {
                    tx.execute_batch(
                        "CREATE INDEX IF NOT EXISTS idx_payload_literals_value
                            ON payload_literals (value)",
                    )?;
                }
            }
            loop_result?;
            crate::db::release_freed_heap_pages();
        } else if let Some(stage) = staged {
            Self::write_staged_payloads_tx(
                &tx,
                stage,
                gen_id,
                full_rewrite,
                &carry,
                &deleted,
                &open_rows,
                &mut path_ids,
                &mut member_files,
                spent,
            )?;
        } else {
            // The serializer threads, started once for the whole write and only
            // when there is more than one extraction and more than one thread to
            // give it. `job_tx` and `done_tx` are moved into the scope below, so
            // they are dropped when it ends on any path, which is what stops the
            // threads; the scope joins them before the write goes on.
            let threads = tuning.threads.min(fresh.len());
            let (job_tx, job_rx) = mpsc::channel::<PayloadJob<'_>>();
            let job_rx = Mutex::new(job_rx);
            let (done_tx, done_rx) = mpsc::channel::<PayloadDone>();
            std::thread::scope(|scope| -> Result<()> {
                let job_tx = job_tx;
                let mut handles = Vec::new();
                if threads > 1 {
                    // Starting and joining the threads is serialization machinery
                    // and is charged to `serialize` with the work it exists for;
                    // left out, it would be an unattributed remainder that grows
                    // with the thread count and with the load the OS is under.
                    let _charge = charge(&mut spent.serialize);
                    for number in 0..threads {
                        let done = done_tx.clone();
                        let jobs = &job_rx;
                        let serialize = tuning.serialize;
                        // A thread the OS will not give is not an error: the write
                        // goes on with the threads it has, or inline with none.
                        match std::thread::Builder::new()
                            .name(format!("devmap-payload-{number}"))
                            .spawn_scoped(scope, move || payload_worker(jobs, done, serialize))
                        {
                            Ok(handle) => handles.push(handle),
                            Err(_) => break,
                        }
                    }
                }
                drop(done_tx);
                let mut feed = if handles.is_empty() {
                    PayloadFeed::Inline {
                        serialize: tuning.serialize,
                        fresh: &fresh,
                    }
                } else {
                    PayloadFeed::Windowed(PayloadWindow {
                        jobs: &job_tx,
                        done: &done_rx,
                        fresh: &fresh,
                        window: PAYLOAD_WINDOW_PER_THREAD * handles.len(),
                        budget: tuning.window_bytes,
                        next_dispatch: 0,
                        held_bytes: 0,
                        arrived: BTreeMap::new(),
                    })
                };
                let inserted = (|| -> Result<()> {
                    // On a cold write into an empty `payload_literals` table, drop
                    // `idx_payload_literals_value` before the bulk insert loop and
                    // rebuild it once afterwards so SQLite sorts the index entries
                    // in one pass instead of doing random B-tree inserts per row.
                    //
                    // Only when the table is empty and `fresh` actually has at
                    // least one insertable literal: incremental writes must keep
                    // the index live to avoid rebuilding retained rows, and
                    // zero-literal writes leave the schema-created index untouched.
                    // Discard any cached `LITERAL_INSERT_SQL` statement before the
                    // drop and again before the rebuild so rusqlite never reuses a
                    // statement planned against the wrong index state.
                    let rebuild_literals_index = {
                        let _charge = charge(&mut spent.literals);
                        let inserting_literals = fresh.iter().any(|extraction| {
                            extraction.literals.iter().any(|lit| {
                                !lit.value.is_empty() && !lit.value.as_bytes().contains(&0)
                            })
                        });
                        if inserting_literals {
                            let literals_table_empty: bool = tx.query_row(
                                "SELECT NOT EXISTS(SELECT 1 FROM payload_literals)",
                                [],
                                |row| row.get(0),
                            )?;
                            if literals_table_empty {
                                tx.prepare_cached(LITERAL_INSERT_SQL)?.discard();
                                tx.execute_batch(
                                    "DROP INDEX IF EXISTS idx_payload_literals_value",
                                )?;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    let loop_result = (|| -> Result<()> {
                        for (index, extraction) in fresh.iter().copied().enumerate() {
                            // The documents of the next extraction in order. See
                            // `save_generation_tuned` for why the thread waiting here
                            // runs nothing but its own inserts.
                            let documents = {
                                let _charge = charge(&mut spent.serialize);
                                feed.take(index)?
                            };
                            // SQLite has no unsigned integer type. Preserve all 64 bits
                            // using the same two's-complement representation as the
                            // extraction cache.
                            let content_hash = extraction.content_hash as i64;
                            let PayloadJson {
                                parse_outcome: parse_json,
                                engine: engine_json,
                                extraction: extraction_frame,
                                extraction_json_bytes: _,
                                entry_wiring,
                                digest,
                                route_sites,
                            } = documents?;
                            let route_sites_bytes = route_sites
                                .as_ref()
                                .map(|s| i64::try_from(s.source_bytes).unwrap_or(i64::MAX));
                            let file_id = Self::ensure_path_id_cached(
                                &tx,
                                &mut path_ids,
                                &extraction.file_path,
                            )?;
                            // The identity this payload was produced with, so a stored
                            // row is usable as a cache fallback without discarding the
                            // staleness guarantee the cache key exists to enforce (SC8).
                            // Since v17 it is also the payload's own key.
                            let identity =
                                devmap_extract::cache::CacheKey::for_extraction(extraction);
                            let (payload_id, payload_state) = {
                                let _charge = charge(&mut spent.payloads);
                                Self::ensure_payload_id(
                                    &tx,
                                    StoredPayload {
                                        file_id,
                                        content_hash,
                                        language: &extraction.language,
                                        grammar_version: &identity.grammar_version,
                                        analyzer_version: &identity.analyzer_version,
                                        parse_outcome_json: &parse_json,
                                        engine_json: &engine_json,
                                        extraction_frame: &extraction_frame,
                                        entry_wiring_json: &entry_wiring,
                                        payload_digest: &digest,
                                        route_sites_bytes,
                                    },
                                )?
                            };
                            // The rows derived from the payload are the payload's, and
                            // are written when it is.
                            Self::write_payload_rows(
                                &tx,
                                payload_id,
                                payload_state,
                                extraction,
                                route_sites.as_ref(),
                                None,
                                spent,
                            )?;
                            // This file's membership as a delta: nothing when its open
                            // row already names this payload, otherwise that row is
                            // closed at this generation and the new payload's opened.
                            {
                                let _charge = charge(&mut spent.file_rows);
                                member_files.insert(file_id);
                                match open_rows.get(&file_id) {
                                    Some((_, open_payload)) if *open_payload == payload_id => {}
                                    existing => {
                                        if let Some((row_id, _)) = existing {
                                            tx.prepare_cached(
                                                "UPDATE file_rows SET valid_to = ?2
                                                  WHERE row_id = ?1 AND valid_to IS NULL",
                                            )?
                                            .execute(params![row_id, gen_id])?;
                                        }
                                        tx.prepare_cached(
                                            "INSERT INTO file_rows (file_id, payload_id, valid_from)
                                             VALUES (?1, ?2, ?3)",
                                        )?
                                        .execute(params![file_id, payload_id, gen_id])?;
                                    }
                                }
                            }
                        }
                        Ok(())
                    })();
                    if rebuild_literals_index {
                        let _charge = charge(&mut spent.literals);
                        let _ = tx
                            .prepare_cached(LITERAL_INSERT_SQL)
                            .map(|stmt| stmt.discard());
                        if loop_result.is_ok() {
                            tx.execute_batch(
                                "CREATE INDEX IF NOT EXISTS idx_payload_literals_value
                                    ON payload_literals (value)",
                            )?;
                        }
                    }
                    loop_result
                })();
                // However the inserts ended: nothing more is handed out, the job
                // channel is closed so the threads stop, and every one of them is
                // joined (a panic of its own, outside the serializer's catch, is
                // remembered and fails the write after all are joined). Joining is
                // charged with the rest of the serialization machinery.
                feed.discard_arrived();
                drop(feed);
                drop(job_tx);
                let mut thread_panicked = false;
                {
                    let _charge = charge(&mut spent.serialize);
                    for handle in handles {
                        thread_panicked |= handle.join().is_err();
                    }
                }
                // Results the threads sent after the last one was consumed are
                // dropped here, on the same guarded path as the arrived ones.
                while let Ok((_, outcome)) = done_rx.try_recv() {
                    discard(outcome);
                }
                inserted?;
                if thread_panicked {
                    return Err(refusal("a payload serializer thread panicked"));
                }
                Ok(())
            })?;
        }

        // Retire the membership this generation does not keep: every row that
        // was open before the write and names a file that is neither carried nor
        // freshly extracted. Deleted files, and on a full rewrite every file
        // the new tree no longer has. Closed rather than deleted, so the
        // retained generations that still held the file keep reading it.
        {
            let _charge = charge(&mut spent.file_rows);
            let mut close = tx.prepare_cached(
                "UPDATE file_rows SET valid_to = ?2 WHERE row_id = ?1 AND valid_to IS NULL",
            )?;
            for (file_id, (row_id, _)) in &open_rows {
                if !member_files.contains(file_id) {
                    close.execute(params![row_id, gen_id])?;
                }
            }
        }

        let mut fast_path_stats = PersistFastPathStats::default();
        let files_membership_changed = !deleted.is_empty()
            || member_files.len() != open_rows.len()
            || member_files.iter().any(|id| !open_rows.contains_key(id));
        let fresh_cmp = if staged.is_none()
            && !opts.verify_every_row
            && !full_rewrite
            && prev_gen.is_some()
            && !files_membership_changed
            && fresh.len() <= 64
        {
            compare_fresh_against_prev(&tx, &fresh, &open_rows, &path_ids)?
        } else {
            FreshComparison::all_changed()
        };
        let packages_unchanged = if !opts.verify_every_row && !full_rewrite {
            if let Some(prev) = prev_gen {
                packages_match_prev(&tx, prev, opts.package_manifests.as_ref())?
            } else {
                false
            }
        } else {
            false
        };

        // Edges come from this build's resolution, always — never from the
        // previous generation.
        //
        // Carrying them forward was sound only while a changed build resolved
        // just the changed files. It no longer does: the build resolves the
        // whole tree so that the analysis means the same thing on both paths,
        // which means `resolution.edges` already holds the current, correct
        // edge for every file, unaffected ones included. Copying the prior
        // generation's rows over the top of that was not a saving — it read
        // rows and re-inserted the same number — it was only a way to keep an
        // older answer.
        //
        // And the answer did drift, in two ways the affected-set closure
        // cannot see. A payload produced by an older extractor stayed until its
        // file's bytes changed. An edge from an unchanged file into a target
        // whose *identity* moved without its name changing — a Go package
        // renamed, an import alias repointed — resolves differently today while
        // the source file itself never entered the affected set. Both showed up
        // as the same symptom: the equality below refusing the write.
        //
        // Writing every resolved edge makes that equality true by construction
        // rather than by argument. It stays below as a regression check.
        // Since v18 the write is the *difference* between the freshly resolved
        // tuple multiset and the one already valid, not the whole set.
        //
        // Measured on this repository: two consecutive builds one appended line
        // apart held 101,446 and 101,447 distinct edge tuples, one appeared and
        // none disappeared — and the store wrote all 102,083 rows again anyway,
        // because the relation was keyed by generation. The comparison below is
        // ~100k in-memory tuple compares; the write that follows is the delta.
        //
        // Nothing above changes: `resolution.edges` is still the whole tree's
        // resolution, so a carried row is one this build re-derived and found
        // identical, not one it declined to look at. That is the distinction the
        // paragraph above is about, and it is why the equality below is still
        // structural.
        //
        // The multiset is built in one pass over `resolution.edges` and the
        // inserts walk that same slice again, so the rows land in the resolver's
        // emission order. Iterating the map instead would have been shorter and
        // was measurably wrong: a `HashMap`'s order is arbitrary and varies per
        // process, so the inserts landed in no order at all, and the read path's
        // sort — which is handed the rows in stored order — lost the nearly
        // sorted input it had been getting for free. A cold `devmap impact` on
        // this repository went 115 ms to 150 ms for **the same instruction
        // count** (1.192 G against 1.188 G) and 32% more cycles: pure memory
        // stalls in a sort with a worse starting order.
        //
        // [`edge_tuple`] is the one owner of what an edge's identity is, called
        // by both passes, so the pass that decides what to write and the pass
        // that writes it cannot come to disagree about which rows they mean.
        //
        // Every field borrows, and the kinds are formatted once each into
        // `kind_labels` rather than once per edge: `format!("{:?}", kind)` for
        // 102,083 edges is 102,083 heap allocations held for the length of the
        // write. It is the same string by construction, because it is the same
        // expression.
        //
        // Since v19 the comparison is itself a difference. An edge belongs to
        // its source file and so does an unresolved call, so a file whose
        // freshly resolved rows digest to what the previous generation recorded
        // holds exactly the rows already stored: nothing of it is read back,
        // nothing of it is compared, and nothing of it is written. The measured
        // shape this addresses is a build that stores one row and reads two
        // hundred thousand -- 107,257 edge rows and 91,703 ledger rows on this
        // repository, 66% of `persist:write`.
        //
        // The digest is over what the *resolver produced*, never over what the
        // caller said was affected. Those differ in exactly the case the
        // paragraphs above describe: an edge from an unchanged file into a
        // target whose identity moved resolves differently today while its
        // source file never enters the affected set. Its digest moves with it
        // and its comparison runs. Scoping on the affected set instead would
        // reintroduce the staleness this loop refuses.
        let scope_by_digest = !opts.verify_every_row && !full_rewrite && prev_gen.is_some();
        let mut stored_edge_digests: std::collections::HashMap<u32, RowSetDigest> =
            std::collections::HashMap::new();
        let mut stored_unresolved_digests: std::collections::HashMap<u32, RowSetDigest> =
            std::collections::HashMap::new();
        // The digest rows open before this write, with the id each is closed by.
        //
        // Read on every write, not only a scoped one: what this build records is
        // the difference between its digests and these, and a build that
        // compared nothing would rewrite a row per file as v27 did. The
        // `stored_*` maps are views of the same rows for the scoped comparison.
        let mut open_digests: std::collections::HashMap<u32, (i64, RowSetDigest, RowSetDigest)> =
            std::collections::HashMap::new();
        {
            let _charge = charge(&mut spent.digests);
            // Both sides keyed by `paths.id`, and the join to `paths` gone with
            // the reason for it.
            //
            // Until v22 the ledger stored `source_file` as text while
            // `edge_rows` stored an id, so this statement had to fetch the path
            // as well and the two scans below compared against different keys
            // for the same file. The ledger stores `source_file_id` now, so
            // there is one key, one column, and no per-row translation on
            // either side.
            let mut stmt = tx.prepare(
                "SELECT file_id, row_id, edge_rows, edge_lo, edge_hi,
                        unresolved_rows, unresolved_lo, unresolved_hi
                   FROM digest_rows
                  WHERE valid_to IS NULL",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let file_id: u32 = row.get(0)?;
                let edges = RowSetDigest::from_columns(row.get(2)?, row.get(3)?, row.get(4)?);
                let unresolved = RowSetDigest::from_columns(row.get(5)?, row.get(6)?, row.get(7)?);
                if scope_by_digest {
                    stored_edge_digests.insert(file_id, edges);
                    stored_unresolved_digests.insert(file_id, unresolved);
                }
                open_digests.insert(file_id, (row.get(1)?, edges, unresolved));
            }
        }

        let mut kind_labels: std::collections::HashMap<EdgeKind, String> =
            std::collections::HashMap::new();
        let edge_charge = charge(&mut spent.edges);
        for edge in resolution.edges_iter() {
            kind_labels
                .entry(edge.edge_kind)
                .or_insert_with(|| format!("{:?}", edge.edge_kind));
        }

        // Scoped digest fast path: when the caller guarantees that resolution
        // outside `affected_paths`/`deleted_paths` was reused verbatim from
        // `prev_gen`, compute `fresh_edge_digests` only for scoped files and
        // verify both the DB live-row count and the in-memory `resolution.edges`
        // live-row count against `stored_edge_digests`. Any disagreement falls
        // back automatically to the full-workspace digest and comparison loop.
        let trust_affected_resolution_scope = self
            .trust_affected_resolution_scope
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        let scoped_resolution_slice = self
            .scoped_resolution_slice
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        let can_try_scoped_digests =
            scope_by_digest && trust_affected_resolution_scope && stale_identity.is_empty();
        let mut scoped_paths: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut scoped_file_ids: std::collections::BTreeSet<u32> =
            std::collections::BTreeSet::new();
        if can_try_scoped_digests {
            for p in &affected {
                scoped_paths.insert(p.as_str());
            }
            for p in &deleted {
                scoped_paths.insert(p.as_str());
            }
            for ext in &fresh {
                scoped_paths.insert(ext.file_path.as_str());
            }
            for &path in &scoped_paths {
                if let Some(&id) = path_ids.get(path) {
                    scoped_file_ids.insert(id);
                } else if let Some(id) = tx
                    .prepare_cached("SELECT id FROM paths WHERE path = ?1")?
                    .query_row(params![path], |row| row.get::<_, u32>(0))
                    .optional()?
                {
                    path_ids.insert(path.to_string(), id);
                    scoped_file_ids.insert(id);
                }
            }
        }

        let mut fresh_edge_digests: std::collections::HashMap<u32, RowSetDigest> =
            std::collections::HashMap::new();
        let mut edge_ids: Vec<Option<(u32, u32)>> = Vec::new();
        let mut edge_ord: u32 = 0;
        let mut used_scoped_edge_digests = false;
        let mut edges_changed = true;
        let mut changed_edge_source_paths: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        if can_try_scoped_digests {
            let expected_live_edges: u64 = stored_edge_digests
                .values()
                .map(|digest| digest.rows)
                .fold(0u64, u64::saturating_add);
            let total_edges: i64 =
                tx.query_row("SELECT COUNT(*) FROM edge_rows", [], |row| row.get(0))?;
            let closed_edges: i64 = tx.query_row(
                "SELECT COUNT(*) FROM edge_rows WHERE valid_to IS NOT NULL",
                [],
                |row| row.get(0),
            )?;
            let actual_live_edges = total_edges.saturating_sub(closed_edges).max(0) as u64;
            if actual_live_edges == expected_live_edges {
                let mut scoped_entries: Vec<(usize, u32, u32)> = Vec::new();
                let mut scoped_ord: u32 = 0;
                let mut unexpected_out_of_scope_edge = false;
                for (index, edge) in resolution.edges_iter().enumerate() {
                    if !deleted.is_empty()
                        && (deleted.contains(edge.source_file)
                            || deleted.contains(edge.target_file))
                    {
                        continue;
                    }
                    scoped_ord += 1;
                    if scoped_paths.contains(edge.source_file) {
                        let src_f_id =
                            Self::ensure_path_id_cached(&tx, &mut path_ids, edge.source_file)?;
                        let tgt_f_id =
                            Self::ensure_path_id_cached(&tx, &mut path_ids, edge.target_file)?;
                        scoped_file_ids.insert(src_f_id);
                        scoped_entries.push((index, src_f_id, tgt_f_id));
                        fresh_edge_digests
                            .entry(src_f_id)
                            .or_default()
                            .absorb(&edge_tuple_ref(edge, &kind_labels, src_f_id, tgt_f_id));
                    } else if scoped_resolution_slice && edge.edge_kind != EdgeKind::WiredTo {
                        unexpected_out_of_scope_edge = true;
                    }
                }
                let stored_scoped_edges: u64 = scoped_file_ids
                    .iter()
                    .filter_map(|id| stored_edge_digests.get(id))
                    .map(|d| d.rows)
                    .fold(0u64, u64::saturating_add);
                let fresh_scoped_edges: u64 = fresh_edge_digests
                    .values()
                    .map(|d| d.rows)
                    .fold(0u64, u64::saturating_add);
                let expected_total_edges = expected_live_edges
                    .saturating_sub(stored_scoped_edges)
                    .saturating_add(fresh_scoped_edges);
                let scoped_edge_count_matches = if scoped_resolution_slice {
                    !unexpected_out_of_scope_edge && u32::try_from(expected_total_edges).is_ok()
                } else {
                    u64::from(scoped_ord) == expected_total_edges
                };
                if scoped_edge_count_matches {
                    used_scoped_edge_digests = true;
                    edge_ord = if scoped_resolution_slice {
                        u32::try_from(expected_total_edges).unwrap_or(u32::MAX)
                    } else {
                        scoped_ord
                    };
                    let mut changed_scoped_files: Vec<u32> = Vec::new();
                    for &fid in &scoped_file_ids {
                        let stored = stored_edge_digests.get(&fid).copied().unwrap_or_default();
                        let fresh_d = fresh_edge_digests.get(&fid).copied().unwrap_or_default();
                        if stored != fresh_d {
                            changed_scoped_files.push(fid);
                        }
                    }
                    if changed_scoped_files.is_empty() {
                        edges_changed = false;
                    } else {
                        let changed_set: std::collections::HashSet<u32> =
                            changed_scoped_files.iter().copied().collect();
                        let scoped_identity = |slot: usize| -> Option<EdgeTuple<'_>> {
                            let (edge_idx, src_f_id, tgt_f_id) = scoped_entries[slot];
                            if !changed_set.contains(&src_f_id) {
                                return None;
                            }
                            Some(edge_tuple_ref(
                                resolution.edge_at(edge_idx),
                                &kind_labels,
                                src_f_id,
                                tgt_f_id,
                            ))
                        };
                        let (scoped_buckets, scoped_chain) =
                            bucket_identities(scoped_entries.len(), scoped_identity);
                        let mut scoped_matched: Vec<bool> = scoped_entries
                            .iter()
                            .map(|(_, src_f_id, _)| !changed_set.contains(src_f_id))
                            .collect();
                        let mut close_edges: Vec<i64> = Vec::new();
                        for chunk in changed_scoped_files.chunks(SCOPED_IN_CHUNK_SIZE) {
                            let sql = format!(
                                "SELECT edge_id, source_file_id, target_file_id, source_symbol,
                                        target_symbol, edge_kind, confidence, resolution, candidate_total
                                 FROM edge_rows
                                 WHERE source_file_id IN ({}) AND valid_to IS NULL",
                                placeholders(chunk.len()),
                            );
                            let mut stmt = tx.prepare(&sql)?;
                            let mut rows = stmt.query(params_from_iter(chunk.iter().copied()))?;
                            while let Some(row) = rows.next()? {
                                let edge_id: i64 = row.get(0)?;
                                let live = EdgeTuple {
                                    source_file_id: row.get(1)?,
                                    target_file_id: row.get(2)?,
                                    source_symbol: std::borrow::Cow::Owned(row.get(3)?),
                                    target_symbol: std::borrow::Cow::Owned(row.get(4)?),
                                    edge_kind: std::borrow::Cow::Owned(row.get(5)?),
                                    confidence: row.get::<_, f64>(6)?.to_bits(),
                                    resolution: row
                                        .get::<_, Option<String>>(7)?
                                        .map(std::borrow::Cow::Owned),
                                    candidate_total: row.get(8)?,
                                };
                                let still_valid = claim_matching_candidate(
                                    &scoped_buckets,
                                    &scoped_chain,
                                    &mut scoped_matched,
                                    &live,
                                    scoped_identity,
                                );
                                if !still_valid {
                                    close_edges.push(edge_id);
                                }
                            }
                        }
                        let mut close = tx.prepare_cached(
                            "UPDATE edge_rows SET valid_to = ?2 WHERE edge_id = ?1 AND valid_to IS NULL",
                        )?;
                        for edge_id in &close_edges {
                            close.execute(params![edge_id, gen_id])?;
                        }
                        let mut insert = tx.prepare_cached(
                            "INSERT INTO edge_rows (source_file_id, target_file_id, source_symbol,
                                                    target_symbol, edge_kind, confidence, resolution,
                                                    candidate_total, valid_from, valid_to)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
                        )?;
                        let mut inserted_count = 0usize;
                        for (slot, &(edge_idx, src_f_id, tgt_f_id)) in
                            scoped_entries.iter().enumerate()
                        {
                            if scoped_matched[slot] {
                                continue;
                            }
                            let tuple = edge_tuple_ref(
                                resolution.edge_at(edge_idx),
                                &kind_labels,
                                src_f_id,
                                tgt_f_id,
                            );
                            insert.execute(params![
                                tuple.source_file_id,
                                tuple.target_file_id,
                                tuple.source_symbol.as_ref(),
                                tuple.target_symbol.as_ref(),
                                tuple.edge_kind.as_ref(),
                                f64::from_bits(tuple.confidence),
                                tuple.resolution.as_deref(),
                                tuple.candidate_total,
                                gen_id,
                            ])?;
                            inserted_count += 1;
                        }
                        edges_changed = !close_edges.is_empty() || inserted_count > 0;
                        if edges_changed {
                            for &fid in &changed_scoped_files {
                                if let Some(path) = tx
                                    .prepare_cached("SELECT path FROM paths WHERE id = ?1")?
                                    .query_row(params![fid], |row| row.get::<_, String>(0))
                                    .optional()?
                                {
                                    changed_edge_source_paths.insert(path);
                                }
                            }
                        }
                    }
                } else {
                    fresh_edge_digests.clear();
                }
            }
        }

        if !used_scoped_edge_digests {
            if scoped_resolution_slice {
                return Err(refusal(
                    "scoped resolution slice cannot fall back to full edge diff without full corpus edges",
                ));
            }
            // Which edges are in this generation at all, and under which path ids.
            //
            // `None` is the one owner of "not in this generation": deleted paths are
            // not extracted, so a resolution over the current tree has no edge
            // touching one, and the guard stays for callers that pass a resolution
            // computed before the deletion. Every pass below reads this rather than
            // re-asking `deleted`, so they cannot come to disagree about which edges
            // they are talking about.
            edge_ids = Vec::with_capacity(resolution.edges_len());
            edge_ord = 0;
            for edge in resolution.edges_iter() {
                if deleted.contains(edge.source_file) || deleted.contains(edge.target_file) {
                    edge_ids.push(None);
                    continue;
                }
                let src_f_id = Self::ensure_path_id_cached(&tx, &mut path_ids, edge.source_file)?;
                let tgt_f_id = Self::ensure_path_id_cached(&tx, &mut path_ids, edge.target_file)?;
                edge_ids.push(Some((src_f_id, tgt_f_id)));
                edge_ord += 1;
            }

            // What this build resolved, per source file, as one comparable value
            // each. Computed on every build and not only on scoped ones: it is what
            // the *next* build compares against, so a build that skipped it would
            // cost the following one the whole saving.
            for (index, edge) in resolution.edges_iter().enumerate() {
                let Some((src_f_id, tgt_f_id)) = edge_ids[index] else {
                    continue;
                };
                fresh_edge_digests
                    .entry(src_f_id)
                    .or_default()
                    .absorb(&edge_tuple_ref(edge, &kind_labels, src_f_id, tgt_f_id));
            }
            // How many rows each of those files *actually* has live, asked of the
            // rows rather than of the record.
            //
            // A digest is a claim a previous build recorded about what it wrote,
            // and a claim is not the store. `incremental_equivalence.rs` is built
            // on the case where the two part company: `drop_stored_edges` deletes
            // live rows behind the write path, standing in for an older kernel that
            // recorded fewer of them, and the build is required to commit the cold
            // answer anyway. A delta that trusted the digest alone would read
            // "unchanged", skip the file, and leave those rows missing for ever —
            // which is the class
            // `stored_edges_that_disagree_with_a_fresh_resolution_are_replaced_not_carried`
            // exists to refuse, and which this loop's own comment refuses in the
            // paragraph above.
            //
            // So a file is skipped only when the rows agree with the record as well
            // as with this build: one integer column per live row, no allocation
            // and no comparison, against the four string allocations and the
            // field-by-field compare the skip avoids.
            //
            // **What it covers, stated because the gap is the safety argument.**
            // Every row added to or removed from a file by anything other than this
            // write path — a repair, an older kernel, a hand-edited database. Not a
            // content column overwritten in place with the row count preserved, and
            // nothing outside a test does that: the only `UPDATE` either ranged
            // table takes in this crate sets `valid_to`, twice, in this function.
            // A row's content is written by its `INSERT` and never again.
            let mut edge_global_count_matches = false;
            let mut live_edge_rows: std::collections::HashMap<u32, u64> =
                std::collections::HashMap::new();
            if scope_by_digest {
                let expected_live_edges: u64 = stored_edge_digests
                    .values()
                    .map(|digest| digest.rows)
                    .fold(0u64, u64::saturating_add);
                // Compute live edge count via covering indexes (`idx_edge_rows_source`
                // and `idx_edge_rows_closed`) to avoid a full table scan of `edge_rows`.
                let total_edges: i64 =
                    tx.query_row("SELECT COUNT(*) FROM edge_rows", [], |row| row.get(0))?;
                let closed_edges: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM edge_rows WHERE valid_to IS NOT NULL",
                    [],
                    |row| row.get(0),
                )?;
                let actual_live_edges = total_edges.saturating_sub(closed_edges).max(0) as u64;
                if actual_live_edges == expected_live_edges {
                    edge_global_count_matches = true;
                } else {
                    live_edge_rows = fresh_edge_digests
                        .keys()
                        .map(|file_id| (*file_id, 0))
                        .collect();
                    let mut stmt =
                        tx.prepare("SELECT source_file_id FROM edge_rows WHERE valid_to IS NULL")?;
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        // A file this build resolved nothing for is not a candidate to
                        // skip, so its live rows need no count — the scan below
                        // compares and closes them either way.
                        if let Some(count) = live_edge_rows.get_mut(&row.get::<_, u32>(0)?) {
                            *count += 1;
                        }
                    }
                }
            }
            // A file is unchanged only when a digest was *found* and matched. The
            // three ways there can be no entry — a v18 store that migrated with an
            // empty table, a file this generation resolved for the first time, a
            // file whose rows the previous build wrote under `verify_every_row` —
            // all land on "compare it", which is v18's behaviour exactly. Absence
            // is never equality.
            let unchanged_edge_files: std::collections::HashSet<u32> = if scope_by_digest {
                fresh_edge_digests
                    .iter()
                    .filter(|(file_id, fresh)| {
                        stored_edge_digests.get(file_id) == Some(*fresh)
                            && (edge_global_count_matches
                                || live_edge_rows.get(file_id) == Some(&fresh.rows))
                    })
                    .map(|(file_id, _)| *file_id)
                    .collect()
            } else {
                std::collections::HashSet::new()
            };

            // A *multiset*, not a set. 475 edge tuples of this repository occur more
            // than once in one generation (1,111 rows); collapsing them would drop
            // rows the analysis counted and make the equality below refuse the
            // build. The multiset is `matched` — one bit per resolved edge — rather
            // than a count per distinct tuple, so two identical edges are two
            // entries that are consumed one at a time.
            //
            // One closure, named and handed to both the bucketing and the search,
            // rather than the same body written out twice. `bucket_identities`'
            // doc says why the two must agree about what an identity *is*; since
            // v19 they must also agree about which indexes are offered at all, and
            // a second copy of the `unchanged_edge_files` test is exactly the drift
            // that doc describes — a structure built under one rule and searched
            // under another, whose symptom is not a crash but a build that keeps
            // rows it should have closed.
            let edge_identity = |index: usize| -> Option<EdgeTuple<'_>> {
                let (src_f_id, tgt_f_id) = edge_ids[index]?;
                // Not a candidate for anything: this file's live rows are not read
                // back, so nothing can claim them, and its fresh rows are already
                // stored, so nothing may insert them.
                if unchanged_edge_files.contains(&src_f_id) {
                    return None;
                }
                Some(edge_tuple_ref(
                    resolution.edge_at(index),
                    &kind_labels,
                    src_f_id,
                    tgt_f_id,
                ))
            };
            let (edge_buckets, edge_chain) =
                bucket_identities(resolution.edges_len(), edge_identity);
            // Pre-claimed rather than left false: an unchanged file's rows are
            // already valid, so the insert loop below must not write them again,
            // and it skips exactly what is marked here.
            let mut edge_matched: Vec<bool> = (0..resolution.edges_len())
                .map(|index| {
                    edge_ids[index]
                        .is_some_and(|(src_f_id, _)| unchanged_edge_files.contains(&src_f_id))
                })
                .collect();

            // The rows already valid, streamed rather than materialised: the probe
            // key is built per row and dropped, so the peak is this map plus the
            // ids that need closing, not a second copy of the generation.
            let mut close_edges: Vec<i64> = Vec::new();
            {
                let mut process_edge_row = |row: &rusqlite::Row<'_>| -> Result<()> {
                    let source_file_id: u32 = row.get(1)?;
                    if unchanged_edge_files.contains(&source_file_id) {
                        return Ok(());
                    }
                    let edge_id: i64 = row.get(0)?;
                    let live = EdgeTuple {
                        source_file_id,
                        target_file_id: row.get(2)?,
                        source_symbol: std::borrow::Cow::Owned(row.get(3)?),
                        target_symbol: std::borrow::Cow::Owned(row.get(4)?),
                        edge_kind: std::borrow::Cow::Owned(row.get(5)?),
                        confidence: row.get::<_, f64>(6)?.to_bits(),
                        // The stored label verbatim, never round-tripped through
                        // `ResolutionKind`: a spelling this binary does not know
                        // would come back `None` from the enum and then compare
                        // equal to a row that genuinely has no resolution, which is
                        // a carried-forward row the reader would label
                        // `Reconstructed` while the writer thought it matched.
                        resolution: row
                            .get::<_, Option<String>>(7)?
                            .map(std::borrow::Cow::Owned),
                        candidate_total: row.get(8)?,
                    };
                    let still_valid = claim_matching_candidate(
                        &edge_buckets,
                        &edge_chain,
                        &mut edge_matched,
                        &live,
                        edge_identity,
                    );
                    if !still_valid {
                        close_edges.push(edge_id);
                    }
                    Ok(())
                };
                if scope_by_digest && edge_global_count_matches {
                    let (changed_live_files, total_stored_live_files) =
                        select_changed_live_files(&stored_edge_digests, &unchanged_edge_files);
                    if changed_live_files.is_empty() {
                        // Every previously-live edge file is unchanged.
                    } else if should_use_full_scan(
                        changed_live_files.len(),
                        total_stored_live_files,
                    ) {
                        let mut stmt = tx.prepare(
                            "SELECT edge_id, source_file_id, target_file_id, source_symbol,
                                target_symbol, edge_kind, confidence, resolution, candidate_total
                         FROM edge_rows WHERE valid_to IS NULL",
                        )?;
                        let mut rows = stmt.query([])?;
                        while let Some(row) = rows.next()? {
                            process_edge_row(row)?;
                        }
                    } else {
                        for chunk in changed_live_files.chunks(SCOPED_IN_CHUNK_SIZE) {
                            let sql = format!(
                            "SELECT edge_id, source_file_id, target_file_id, source_symbol,
                                    target_symbol, edge_kind, confidence, resolution, candidate_total
                             FROM edge_rows
                             WHERE source_file_id IN ({}) AND valid_to IS NULL",
                            placeholders(chunk.len()),
                        );
                            let mut stmt = tx.prepare(&sql)?;
                            let mut rows = stmt.query(params_from_iter(chunk.iter().copied()))?;
                            while let Some(row) = rows.next()? {
                                process_edge_row(row)?;
                            }
                        }
                    }
                } else {
                    let mut stmt = tx.prepare(
                        "SELECT edge_id, source_file_id, target_file_id, source_symbol,
                            target_symbol, edge_kind, confidence, resolution, candidate_total
                     FROM edge_rows WHERE valid_to IS NULL",
                    )?;
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        process_edge_row(row)?;
                    }
                }
            }
            {
                let mut close = tx.prepare_cached(
                    "UPDATE edge_rows SET valid_to = ?2 WHERE edge_id = ?1 AND valid_to IS NULL",
                )?;
                for edge_id in &close_edges {
                    close.execute(params![edge_id, gen_id])?;
                }
                // `prepare_cached` so this 10-parameter INSERT is compiled once per
                // transaction rather than once per edge. It is the writer's
                // highest-frequency statement on a cold build — one execution per
                // resolved edge, 102,083 of them here — and on an incremental build
                // it now runs for the delta alone.
                let mut insert = tx.prepare_cached(
                    "INSERT INTO edge_rows (source_file_id, target_file_id, source_symbol,
                                        target_symbol, edge_kind, confidence, resolution,
                                        candidate_total, valid_from, valid_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
                )?;
                // In emission order, and only the copies the live set did not
                // already supply: a tuple wanted three times and valid twice is
                // inserted once, at the position of its first occurrence.
                let mut inserted_count = 0usize;
                for (index, edge) in resolution.edges_iter().enumerate() {
                    let Some((src_f_id, tgt_f_id)) = edge_ids[index] else {
                        continue;
                    };
                    if edge_matched[index] {
                        continue;
                    }
                    let tuple = edge_tuple_ref(edge, &kind_labels, src_f_id, tgt_f_id);
                    insert.execute(params![
                        tuple.source_file_id,
                        tuple.target_file_id,
                        tuple.source_symbol.as_ref(),
                        tuple.target_symbol.as_ref(),
                        tuple.edge_kind.as_ref(),
                        f64::from_bits(tuple.confidence),
                        tuple.resolution.as_deref(),
                        tuple.candidate_total,
                        gen_id,
                    ])?;
                    inserted_count += 1;
                    changed_edge_source_paths.insert(edge.source_file.to_string());
                }
                edges_changed = !close_edges.is_empty() || inserted_count > 0;
                if !close_edges.is_empty() {
                    for (&fid, digest) in &stored_edge_digests {
                        if digest.rows > 0 && !unchanged_edge_files.contains(&fid) {
                            if let Some(path) = tx
                                .prepare_cached("SELECT path FROM paths WHERE id = ?1")?
                                .query_row(params![fid], |row| row.get::<_, String>(0))
                                .optional()?
                            {
                                changed_edge_source_paths.insert(path);
                            }
                        }
                    }
                }
            }
        } // end if !used_scoped_edge_digests
          // One span from the kind labels to the last insert: the identity index,
          // the scan of live rows, the closes and the inserts are the edge delta,
          // and charging them separately would invite a reader to fix the cheapest
          // of four passes that only exist together.
        drop(edge_charge);

        // The analysis must have been computed over the edge set being stored.
        //
        // These two numbers come from different places: `edge_ord` counts the
        // rows this generation will hold, while `total_edges` is what the
        // analyser actually saw. Every consumer of `dead_symbols` and
        // `communities` assumes they are the same set. They once were not. A
        // build that resolved only the changed files handed the analyser 63 of
        // 15,017 edges and committed a generation with 433 dead-code candidates
        // instead of 14; the graph was intact and only the analysis of it was
        // wrong, so nothing failed and `devmap dead` reported plainly-called
        // symbols as callerless.
        //
        // Now that every resolved edge is stored, agreement is structural: both
        // sides count the same `resolution.edges`. The check stays because it
        // costs one comparison and it is the thing that caught the carry-forward
        // drift — a generation whose stored edges came from an older extractor
        // than its analysis. It should now be unfailable; if it ever fires
        // again, a *new* asymmetry has been introduced between what this
        // function stores and what the caller analysed.
        //
        // Deletions are covered too, rather than exempted. The worry was that
        // `--deleted` drops rows the analyser had counted, but it cannot: a
        // deleted file is not extracted, so a resolution over the current tree
        // has no edge touching it, and the carried-forward rows that did are
        // dropped on both sides of this equality. Checked as well as argued —
        // 30 randomised deletion builds (6–25 files, up to a third removed)
        // held it exactly. Exempting the case would have left the watcher, the
        // most frequent writer of all, unguarded precisely when it deletes.
        if edge_ord as usize != analysis.total_edges {
            return Err(refusal(format!(
                "generation would store {edge_ord} edges but its analysis was computed over {}; \
                 dead-code and community results would describe a different graph than the one stored",
                analysis.total_edges
            )));
        }

        // The inventory of what this generation could not read.
        //
        // Two halves with different provenance and one rule. The extraction
        // gaps are derived here, from the same `extractions` slice the caller
        // analysed, through `devmap_analyze::extraction_gaps` — the owner
        // `extraction_coverage` folds — so a stored path list and the counts in
        // `AnalysisStatus` cannot describe different files. The discovery
        // refusals cannot be derived from anything: a refused file has no
        // `Extraction` at all, so they arrive on `opts` from whoever walked the
        // tree.
        //
        // Deleted paths are excluded on both halves. A file the caller is
        // removing from the generation must not leave a coverage row behind
        // claiming the graph is missing something it no longer contains.
        let mut gap_rows: Vec<(String, String, String)> = Vec::new();
        let gap_charge = charge(&mut spent.gaps);
        // The extraction gaps carry forward exactly as the file rows above do,
        // and for the same reason: a differential write is handed only the
        // extractions it re-read, so deriving the whole inventory from them
        // would drop every gap in a file this batch did not touch. Gating on
        // `carry` (not just `deleted || affected`) ensures that any file whose
        // content hash or extractor identity moved — even when omitted from
        // `affected_paths`, such as a full-slice write with `deleted_paths`
        // non-empty — drops its stale gap from `prev_gen` and relies on its
        // fresh extraction below.
        if let Some(prev) = prev_gen {
            if !full_rewrite {
                let mut stmt = tx.prepare(
                    "SELECT gap, path, reason FROM generation_coverage_gaps
                     WHERE generation_id = ?1 AND gap NOT IN (?2, ?3, ?4, ?5)",
                )?;
                let rows = stmt.query_map(
                    params![
                        prev,
                        crate::coverage::GAP_DISCOVERY_REFUSED,
                        crate::coverage::GAP_OVER_LIMIT,
                        // Re-derived from this write's own resolution below.
                        crate::coverage::GAP_RESOLUTION_BUDGET,
                        crate::coverage::GAP_EXCLUDED_BY_POLICY
                    ],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )?;
                for row in rows {
                    let (gap, path, reason) = row?;
                    if !carry.contains(&path) {
                        continue;
                    }
                    gap_rows.push((gap, path, reason));
                }
            }
        }
        for entry in devmap_analyze::extraction_gaps(extractions) {
            if deleted.contains(&entry.path) {
                continue;
            }
            gap_rows.push((entry.gap.label().to_string(), entry.path, entry.reason));
        }
        // A resolution budget that degraded candidate lists. Read off the
        // ledger rows this write is about to store, so the gap and the rows it
        // describes are one fact.
        for budget in resolution.budget_gaps_view() {
            gap_rows.push((
                crate::coverage::GAP_RESOLUTION_BUDGET.to_string(),
                format!("resolve:{}", budget.limit),
                budget.describe(),
            ));
        }
        // The refusal half is never carried forward here. It cannot be: a
        // refused path has no `Extraction`, so this function has no way to tell
        // a path the caller re-decided from one it never looked at. The caller
        // that walked the tree owns that decision — the cold walk replaces the
        // inventory outright, the drain carries it minus its affected set — and
        // hands the whole answer down.
        //
        // Deleted paths are *not* excluded. A containment refusal deliberately
        // deletes the path's rows while charging the refusal to coverage; that
        // is the drain agreeing with `devmap build` about where the repository
        // ends, and dropping the row here would make the refusal invisible on
        // the one path that produces it most.
        drop(gap_charge);
        let measured_refusals = match &opts.discovery_refusals {
            Some(refusals) => {
                // Deduplicated by path, because the count below is checked
                // against `COUNT(*)` of the rows and the table is keyed by
                // path: a caller that names one file twice would otherwise
                // claim a refusal the inventory cannot hold.
                let unique: std::collections::BTreeMap<&str, &str> = refusals
                    .iter()
                    .map(|refusal| (refusal.path.as_str(), refusal.reason.as_str()))
                    .collect();
                for (path, reason) in &unique {
                    gap_rows.push((
                        crate::coverage::GAP_DISCOVERY_REFUSED.to_string(),
                        (*path).to_string(),
                        (*reason).to_string(),
                    ));
                }
                Some(unique.len())
            }
            None => None,
        };
        // The same guard the edge count above gets, for the same reason: the
        // number a consumer reads and the rows it is supposed to count come
        // from two places, and nothing but this obliges them to agree. Getting
        // it wrong is not a cosmetic mismatch — `discovery_refused_files` caps
        // the dead-code confidence, so a summary claiming a refusal the
        // inventory cannot name is a graph degraded for a file nobody can look
        // at, and a summary claiming none while rows exist is the over-claim
        // this whole inventory exists to end.
        // Over-limit rows, whole, with the same two-halves guard. Compared by
        // path set and with "not measured" read as empty: a writer that did not
        // walk the tree passes neither, and one that did passes both.
        let over_limit_paths: std::collections::BTreeSet<&str> = opts
            .over_limit
            .iter()
            .flatten()
            .map(|row| row.path.as_str())
            .collect();
        let analysed_over_limit: std::collections::BTreeSet<&str> = analysis
            .over_limit_files
            .iter()
            .flatten()
            .map(|file| file.path.as_str())
            .collect();
        if over_limit_paths != analysed_over_limit {
            return Err(refusal(format!(
                "generation would store over-limit rows for {over_limit_paths:?} but its \
                 analysis records {analysed_over_limit:?}; the two must be one measurement"
            )));
        }
        for row in opts.over_limit.iter().flatten() {
            gap_rows.push((
                crate::coverage::GAP_OVER_LIMIT.to_string(),
                row.path.clone(),
                row.reason.clone(),
            ));
        }
        if measured_refusals != analysis.discovery_refused_files {
            return Err(refusal(format!(
                "generation would store {measured_refusals:?} discovery refusal(s) but its \
                 analysis was computed over {:?}; `discovery_refused_files` is derived from \
                 the inventory and the two must be one measurement",
                analysis.discovery_refused_files
            )));
        }
        if let Some(excluded) = excluded_by_policy {
            let mut unique: std::collections::BTreeMap<&str, &str> =
                std::collections::BTreeMap::new();
            for row in excluded {
                unique
                    .entry(row.path.as_str())
                    .or_insert(row.reason.as_str());
            }
            for (path, reason) in unique {
                gap_rows.push((
                    crate::coverage::GAP_EXCLUDED_BY_POLICY.to_string(),
                    path.to_string(),
                    reason.to_string(),
                ));
            }
        } else if let Some(prev) = prev_gen {
            if !full_rewrite {
                let mut stmt = tx.prepare(
                    "SELECT path, reason FROM generation_coverage_gaps
                     WHERE generation_id = ?1 AND gap = ?2",
                )?;
                let rows = stmt.query_map(
                    params![prev, crate::coverage::GAP_EXCLUDED_BY_POLICY],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )?;
                for row in rows {
                    let (path, reason) = row?;
                    if unique_paths.contains(path.as_str()) || deleted.contains(&path) {
                        continue;
                    }
                    gap_rows.push((
                        crate::coverage::GAP_EXCLUDED_BY_POLICY.to_string(),
                        path,
                        reason,
                    ));
                }
            }
        }
        let coverage_gaps_unchanged = if scope_by_digest {
            if let Some(prev) = prev_gen {
                coverage_gaps_match_prev(&tx, prev, &gap_rows)?
            } else {
                false
            }
        } else {
            false
        };
        {
            let _charge = charge(&mut spent.gaps);
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO generation_coverage_gaps
                 (generation_id, gap, path, reason)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (gap, path, reason) in &gap_rows {
                insert.execute(params![gen_id, gap, path, reason])?;
            }
        }

        // v36: normalized architectural layers, subsystems, file membership,
        // and cross-subsystem edges so live queries never read `analysis_json`.
        let (arch_layer_ranks, arch_subsystem_layers) = {
            let mut carried_arch = None;
            if scope_by_digest
                && !edges_changed
                && !files_membership_changed
                && fresh_cmp.arch_inputs_unchanged
            {
                if let Some(prev) = prev_gen {
                    let prev_counts = (
                        tx.query_row(
                            "SELECT COUNT(*) FROM generation_layers WHERE generation_id = ?1",
                            params![prev],
                            |row| row.get::<_, i64>(0),
                        )? as usize,
                        tx.query_row(
                            "SELECT COUNT(*) FROM generation_subsystems WHERE generation_id = ?1",
                            params![prev],
                            |row| row.get::<_, i64>(0),
                        )? as usize,
                        tx.query_row(
                            "SELECT COUNT(*) FROM generation_file_subsystems WHERE generation_id = ?1",
                            params![prev],
                            |row| row.get::<_, i64>(0),
                        )? as usize,
                        tx.query_row(
                            "SELECT COUNT(*) FROM generation_subsystem_edges WHERE generation_id = ?1",
                            params![prev],
                            |row| row.get::<_, i64>(0),
                        )? as usize,
                    );
                    let matches_supplied = match opts.architecture.as_ref() {
                        Some(arch) => {
                            prev_counts.0 == arch.layers.len()
                                && prev_counts.1 == arch.subsystems.len()
                                && prev_counts.2 == arch.files.len()
                                && prev_counts.3 == arch.edges.len()
                        }
                        None => prev_counts.2 == member_files.len(),
                    };
                    if matches_supplied && (prev_counts.0 > 0 || prev_counts.2 == 0) {
                        tx.execute(
                            "INSERT INTO generation_layers
                             (generation_id, layer_name, rank, subsystem_count, file_count)
                             SELECT ?1, layer_name, rank, subsystem_count, file_count
                               FROM generation_layers WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        tx.execute(
                            "INSERT INTO generation_subsystems
                             (generation_id, subsystem_id, name, layer_name, parent_id, depth,
                              summary, cohesion_score, file_count, symbol_count, entry_points_json)
                             SELECT ?1, subsystem_id, name, layer_name, parent_id, depth,
                                    summary, cohesion_score, file_count, symbol_count, entry_points_json
                               FROM generation_subsystems WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        tx.execute(
                            "INSERT INTO generation_file_subsystems
                             (generation_id, file_id, subsystem_id, layer_name, is_entry_point)
                             SELECT ?1, file_id, subsystem_id, layer_name, is_entry_point
                               FROM generation_file_subsystems WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        tx.execute(
                            "INSERT INTO generation_subsystem_edges
                             (generation_id, source_subsystem, target_subsystem, edge_count, sample_edges_json)
                             SELECT ?1, source_subsystem, target_subsystem, edge_count, sample_edges_json
                               FROM generation_subsystem_edges WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        let mut layer_ranks = std::collections::BTreeMap::new();
                        {
                            let mut stmt = tx.prepare(
                                "SELECT layer_name, rank FROM generation_layers WHERE generation_id = ?1",
                            )?;
                            let mut rows = stmt.query(params![gen_id])?;
                            while let Some(row) = rows.next()? {
                                layer_ranks.insert(row.get::<_, String>(0)?, row.get::<_, i32>(1)?);
                            }
                        }
                        let mut subsystem_layers = std::collections::BTreeMap::new();
                        {
                            let mut stmt = tx.prepare(
                                "SELECT subsystem_id, layer_name FROM generation_subsystems WHERE generation_id = ?1",
                            )?;
                            let mut rows = stmt.query(params![gen_id])?;
                            while let Some(row) = rows.next()? {
                                subsystem_layers
                                    .insert(row.get::<_, String>(0)?, row.get::<_, String>(1)?);
                            }
                        }
                        fast_path_stats.architecture_carried = true;
                        carried_arch = Some((layer_ranks, subsystem_layers));
                    }
                }
            }
            if let Some(carried) = carried_arch {
                carried
            } else {
                let mut arch = match opts.architecture {
                    Some(arch) => arch,
                    None => crate::architecture::derive_generation_architecture_view(
                        gen_id,
                        extractions,
                        resolution,
                        analysis,
                    ),
                };
                arch.generation_id = gen_id;
                let layer_ranks: std::collections::BTreeMap<String, i32> = arch
                    .layers
                    .iter()
                    .map(|l| (l.layer_name.clone(), l.rank))
                    .collect();
                let subsystem_layers: std::collections::BTreeMap<String, String> = arch
                    .subsystems
                    .iter()
                    .map(|s| (s.subsystem_id.clone(), s.layer_name.clone()))
                    .collect();
                let mut insert_layer = tx.prepare(
                    "INSERT INTO generation_layers
                 (generation_id, layer_name, rank, subsystem_count, file_count)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for layer in &arch.layers {
                    insert_layer.execute(params![
                        gen_id,
                        layer.layer_name,
                        layer.rank,
                        layer.subsystem_count,
                        layer.file_count,
                    ])?;
                }
                let mut insert_subsystem = tx.prepare(
                    "INSERT INTO generation_subsystems
                 (generation_id, subsystem_id, name, layer_name, parent_id, depth,
                  summary, cohesion_score, file_count, symbol_count, entry_points_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )?;
                for sub in &arch.subsystems {
                    let entry_points_json =
                        serde_json::to_string(&sub.entry_points).map_err(|e| {
                            refusal(format!(
                                "subsystem entry_points serialization failed for {}: {e}",
                                sub.subsystem_id
                            ))
                        })?;
                    insert_subsystem.execute(params![
                        gen_id,
                        sub.subsystem_id,
                        sub.name,
                        sub.layer_name,
                        sub.parent_id,
                        sub.depth,
                        sub.summary,
                        f64::from(sub.cohesion_score),
                        sub.file_count,
                        sub.symbol_count,
                        entry_points_json,
                    ])?;
                }
                let mut insert_file_sub = tx.prepare(
                    "INSERT OR REPLACE INTO generation_file_subsystems
                 (generation_id, file_id, subsystem_id, layer_name, is_entry_point)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for file in &arch.files {
                    let file_id = Self::ensure_path_id_cached(&tx, &mut path_ids, &file.file_path)?;
                    insert_file_sub.execute(params![
                        gen_id,
                        file_id,
                        file.subsystem_id,
                        file.layer_name,
                        file.is_entry_point as i32,
                    ])?;
                }
                let mut insert_sub_edge = tx.prepare(
                    "INSERT INTO generation_subsystem_edges
                 (generation_id, source_subsystem, target_subsystem, edge_count, sample_edges_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for edge in &arch.edges {
                    let sample_edges_json =
                        serde_json::to_string(&edge.sample_edges).map_err(|e| {
                            refusal(format!(
                                "subsystem sample_edges serialization failed for {}->{}: {e}",
                                edge.source_subsystem, edge.target_subsystem
                            ))
                        })?;
                    insert_sub_edge.execute(params![
                        gen_id,
                        edge.source_subsystem,
                        edge.target_subsystem,
                        edge.edge_count,
                        sample_edges_json,
                    ])?;
                }
                (layer_ranks, subsystem_layers)
            }
        };

        // D17: the unresolved-call ledger. Written inside the same transaction
        // as everything else, so a generation can never be observable while
        // claiming a completeness it did not record.
        // One prepared statement for the whole ledger. A repository of this size
        // produces tens of thousands of unresolved calls per generation, and
        // re-preparing the INSERT for each one cost seconds of the build — the
        // self-build gate caught it as a regression the moment this table
        // landed.
        //
        // Written as a validity range since v18, exactly as the edges above
        // are, and for the same measurement: two consecutive builds one appended
        // line apart held 89,743 rows and **65,567 distinct tuples on both
        // sides, with nothing appearing and nothing disappearing** — a ledger
        // that had not changed at all and was rewritten in full every time.
        // Declared out here because the digest write below reads it, and the
        // block it is filled in is scoped to the charge it belongs to.
        let mut fresh_unresolved_digests: std::collections::HashMap<u32, RowSetDigest> =
            std::collections::HashMap::new();
        let mut used_scoped_unresolved_digests = false;
        let mut unresolved_changed = true;
        {
            let _charge = charge(&mut spent.unresolved);
            if can_try_scoped_digests {
                let expected_live_unresolved: u64 = stored_unresolved_digests
                    .values()
                    .map(|digest| digest.rows)
                    .fold(0u64, u64::saturating_add);
                let total_unresolved: i64 =
                    tx.query_row("SELECT COUNT(*) FROM unresolved_rows", [], |row| row.get(0))?;
                let closed_unresolved: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM unresolved_rows WHERE valid_to IS NOT NULL",
                    [],
                    |row| row.get(0),
                )?;
                let actual_live_unresolved =
                    total_unresolved.saturating_sub(closed_unresolved).max(0) as u64;
                if actual_live_unresolved == expected_live_unresolved {
                    let mut scoped_entries: Vec<(usize, u32)> = Vec::new();
                    let mut scratch = String::new();
                    for (index, unresolved) in resolution.unresolved_iter().enumerate() {
                        if scoped_paths.contains(unresolved.source_file) {
                            let file_id = Self::ensure_path_id_cached(
                                &tx,
                                &mut path_ids,
                                unresolved.source_file,
                            )?;
                            scoped_file_ids.insert(file_id);
                            scoped_entries.push((index, file_id));
                            absorb_unresolved_digest(
                                &mut fresh_unresolved_digests,
                                file_id,
                                unresolved,
                                &mut scratch,
                            );
                        }
                    }
                    let stored_scoped_unresolved: u64 = scoped_file_ids
                        .iter()
                        .filter_map(|id| stored_unresolved_digests.get(id))
                        .map(|d| d.rows)
                        .fold(0u64, u64::saturating_add);
                    let fresh_scoped_unresolved: u64 = fresh_unresolved_digests
                        .values()
                        .map(|d| d.rows)
                        .fold(0u64, u64::saturating_add);
                    let expected_total_unresolved = expected_live_unresolved
                        .saturating_sub(stored_scoped_unresolved)
                        .saturating_add(fresh_scoped_unresolved);
                    let scoped_unresolved_count_matches = if scoped_resolution_slice {
                        fresh_scoped_unresolved == resolution.unresolved_len() as u64
                    } else {
                        resolution.unresolved_len() as u64 == expected_total_unresolved
                    };
                    if scoped_unresolved_count_matches {
                        used_scoped_unresolved_digests = true;
                        let mut changed_scoped_files: Vec<u32> = Vec::new();
                        for &fid in &scoped_file_ids {
                            let stored = stored_unresolved_digests
                                .get(&fid)
                                .copied()
                                .unwrap_or_default();
                            let fresh_d = fresh_unresolved_digests
                                .get(&fid)
                                .copied()
                                .unwrap_or_default();
                            if stored != fresh_d {
                                changed_scoped_files.push(fid);
                            }
                        }
                        if changed_scoped_files.is_empty() {
                            unresolved_changed = false;
                        } else {
                            let changed_set: std::collections::HashSet<u32> =
                                changed_scoped_files.iter().copied().collect();
                            const UNASSIGNED: i64 = i64::MIN;
                            const UNASSIGNED_SLOT: u32 = u32::MAX;
                            let mut slot_of_text: std::collections::HashMap<std::rc::Rc<str>, u32> =
                                std::collections::HashMap::new();
                            let mut slot_text: Vec<std::rc::Rc<str>> = Vec::new();
                            let mut reason_slots: Vec<u32> =
                                vec![UNASSIGNED_SLOT; scoped_entries.len()];
                            let mut class_slots: Vec<u32> =
                                vec![UNASSIGNED_SLOT; scoped_entries.len()];
                            {
                                let mut scratch = String::new();
                                let slot_for = |text: &str,
                                                slot_of_text: &mut std::collections::HashMap<
                                    std::rc::Rc<str>,
                                    u32,
                                >,
                                                slot_text: &mut Vec<std::rc::Rc<str>>|
                                 -> Result<u32> {
                                    if let Some(slot) = slot_of_text.get(text) {
                                        return Ok(*slot);
                                    }
                                    let slot = u32::try_from(slot_text.len()).map_err(|_| {
                                            refusal(
                                                "unresolved ledger text count exceeds u32 slot capacity",
                                            )
                                        })?;
                                    if slot == UNASSIGNED_SLOT {
                                        return Err(refusal(
                                                "unresolved ledger text count exceeds u32 slot capacity",
                                            ));
                                    }
                                    let owned: std::rc::Rc<str> = std::rc::Rc::from(text);
                                    slot_text.push(std::rc::Rc::clone(&owned));
                                    slot_of_text.insert(owned, slot);
                                    Ok(slot)
                                };
                                let mut by_reason: std::collections::HashMap<
                                    std::rc::Rc<str>,
                                    u32,
                                > = std::collections::HashMap::new();
                                for (slot_idx, &(unres_idx, fid)) in
                                    scoped_entries.iter().enumerate()
                                {
                                    if !changed_set.contains(&fid) {
                                        continue;
                                    }
                                    use std::fmt::Write as _;
                                    let unresolved = resolution.unresolved_at(unres_idx);
                                    let reason_slot = match unresolved.resolution {
                                        devmap_resolve::model::Resolution::Unresolved {
                                            reason,
                                        } => {
                                            if let Some(slot) = by_reason.get(reason.as_str()) {
                                                *slot
                                            } else {
                                                scratch.clear();
                                                let _ = write!(
                                                    scratch,
                                                    "Unresolved {{ reason: {reason:?} }}"
                                                );
                                                let slot = slot_for(
                                                    &scratch,
                                                    &mut slot_of_text,
                                                    &mut slot_text,
                                                )?;
                                                by_reason.insert(
                                                    std::rc::Rc::from(reason.as_str()),
                                                    slot,
                                                );
                                                slot
                                            }
                                        }
                                        other => {
                                            scratch.clear();
                                            let _ = write!(scratch, "{other:?}");
                                            slot_for(&scratch, &mut slot_of_text, &mut slot_text)?
                                        }
                                    };
                                    reason_slots[slot_idx] = reason_slot;
                                    class_slots[slot_idx] = slot_for(
                                        unresolved.class.label(),
                                        &mut slot_of_text,
                                        &mut slot_text,
                                    )?;
                                }
                            }
                            let mut slot_ids: Vec<i64> = vec![UNASSIGNED; slot_text.len()];
                            if !slot_text.is_empty() {
                                if slot_text.len() <= INCREMENTAL_TEXT_LOOKUP_LIMIT {
                                    let mut lookup = tx.prepare_cached(
                                        "SELECT id FROM unresolved_texts WHERE text = ?1",
                                    )?;
                                    for (slot, text) in slot_text.iter().enumerate() {
                                        if let Some(id) = lookup
                                            .query_row(params![text.as_ref()], |row| {
                                                row.get::<_, i64>(0)
                                            })
                                            .optional()?
                                        {
                                            slot_ids[slot] = id;
                                        }
                                    }
                                } else {
                                    let mut stmt =
                                        tx.prepare("SELECT id, text FROM unresolved_texts")?;
                                    let mut rows = stmt.query([])?;
                                    while let Some(row) = rows.next()? {
                                        let text = row.get_ref(1)?.as_str()?;
                                        if let Some(slot) = slot_of_text.get(text) {
                                            slot_ids[*slot as usize] = row.get(0)?;
                                        }
                                    }
                                }
                                let mut fresh_slots: Vec<u32> = (0..slot_text.len() as u32)
                                    .filter(|slot| slot_ids[*slot as usize] == UNASSIGNED)
                                    .collect();
                                fresh_slots.sort_unstable_by(|left, right| {
                                    slot_text[*left as usize].cmp(&slot_text[*right as usize])
                                });
                                insert_fresh_texts(&tx, &slot_text, &fresh_slots, &mut slot_ids)?;
                            }
                            let scoped_identity = |slot_idx: usize| -> Option<UnresolvedTuple<'_>> {
                                let (unres_idx, fid) = scoped_entries[slot_idx];
                                if !changed_set.contains(&fid) {
                                    return None;
                                }
                                let unresolved = resolution.unresolved_at(unres_idx);
                                Some(UnresolvedTuple {
                                    source_file_id: fid,
                                    source_symbol: std::borrow::Cow::Borrowed(
                                        unresolved.source_symbol,
                                    ),
                                    callee_name: std::borrow::Cow::Borrowed(unresolved.callee_name),
                                    reason_id: slot_ids[reason_slots[slot_idx] as usize],
                                    classification_id: slot_ids[class_slots[slot_idx] as usize],
                                    receiver: unresolved.receiver.map(std::borrow::Cow::Borrowed),
                                })
                            };
                            let (ledger_buckets, ledger_chain) =
                                bucket_identities(scoped_entries.len(), scoped_identity);
                            let mut ledger_matched: Vec<bool> = scoped_entries
                                .iter()
                                .map(|&(_, fid)| !changed_set.contains(&fid))
                                .collect();
                            let mut close_rows: Vec<i64> = Vec::new();
                            for chunk in changed_scoped_files.chunks(SCOPED_IN_CHUNK_SIZE) {
                                let sql = format!(
                                    "SELECT unresolved_id, source_file_id, source_symbol, callee_name,
                                            reason_id, classification_id, receiver
                                     FROM unresolved_rows
                                     WHERE source_file_id IN ({}) AND valid_to IS NULL",
                                    placeholders(chunk.len()),
                                );
                                let mut stmt = tx.prepare(&sql)?;
                                let mut rows =
                                    stmt.query(params_from_iter(chunk.iter().copied()))?;
                                while let Some(row) = rows.next()? {
                                    let unresolved_id: i64 = row.get(0)?;
                                    let live = UnresolvedTuple {
                                        source_file_id: row.get(1)?,
                                        source_symbol: std::borrow::Cow::Owned(row.get(2)?),
                                        callee_name: std::borrow::Cow::Owned(row.get(3)?),
                                        reason_id: row.get(4)?,
                                        classification_id: row.get(5)?,
                                        receiver: row
                                            .get::<_, Option<String>>(6)?
                                            .map(std::borrow::Cow::Owned),
                                    };
                                    let still_valid = claim_matching_candidate(
                                        &ledger_buckets,
                                        &ledger_chain,
                                        &mut ledger_matched,
                                        &live,
                                        scoped_identity,
                                    );
                                    if !still_valid {
                                        close_rows.push(unresolved_id);
                                    }
                                }
                            }
                            let mut close = tx.prepare_cached(
                                "UPDATE unresolved_rows SET valid_to = ?2
                                  WHERE unresolved_id = ?1 AND valid_to IS NULL",
                            )?;
                            for unresolved_id in &close_rows {
                                close.execute(params![unresolved_id, gen_id])?;
                            }
                            let mut inserted_count = 0usize;
                            let stmt = BoundStmt::prepare(&tx, UNRESOLVED_INSERT_SQL)?;
                            let valid_from = i64::from(gen_id);
                            for (slot_idx, still_valid) in ledger_matched.iter().enumerate() {
                                if *still_valid {
                                    continue;
                                }
                                let Some(tuple) = scoped_identity(slot_idx) else {
                                    continue;
                                };
                                stmt.bind_i64(1, i64::from(tuple.source_file_id))?;
                                stmt.bind_text(2, tuple.source_symbol.as_ref())?;
                                stmt.bind_text(3, tuple.callee_name.as_ref())?;
                                stmt.bind_i64(4, tuple.reason_id)?;
                                stmt.bind_i64(5, tuple.classification_id)?;
                                match tuple.receiver.as_deref() {
                                    Some(receiver) => stmt.bind_text(6, receiver)?,
                                    None => stmt.bind_null(6)?,
                                }
                                stmt.bind_i64(7, valid_from)?;
                                stmt.step_done()?;
                                inserted_count += 1;
                            }
                            unresolved_changed = !close_rows.is_empty() || inserted_count > 0;
                        }
                    } else {
                        fresh_unresolved_digests.clear();
                    }
                }
            }

            if !used_scoped_unresolved_digests {
                if scoped_resolution_slice {
                    return Err(refusal(
                        "scoped resolution slice cannot fall back to full unresolved diff without full corpus unresolved list",
                    ));
                }
                // 12,424 ledger tuples of this repository occur more than once in
                // one generation (36,600 rows), so this is a multiset too — and
                // `matched`, one bit a row, is what makes it one.
                //
                // The row's identity, as ids.
                //
                // Three of its six columns are interned since v22 — the path into
                // `paths`, the reason and the classification into
                // `unresolved_texts` — so this resolves each distinct text to its
                // id once, here, and everything downstream compares integers.
                //
                // The reason text stored is `format!("{:?}", resolution)`, once
                // per distinct value. `Resolution::Unresolved` is almost every
                // row of a cold DevCouncil build (about 72,000 distinct reasons
                // across 291,500 rows). Formatting that variant's derive spelling
                // on every duplicate was about 40 ms of this span. The common
                // variant is written `Unresolved { reason: {reason:?} }`, which
                // is what the derive emits, and every other variant still goes
                // through `{:?}`. A miss inserts the formatted text; a hit
                // reuses the slot and does not format again.
                //
                // Interning against the *persisted* pool, not a fresh one per
                // write: the id has to mean the same text as it did in the stored
                // rows this write is about to compare against, so the pool is read
                // in once and only genuinely new texts are inserted. On this
                // repository that is 46,978 rows read and, on an incremental build,
                // a handful written.
                //
                // The pool is streamed against the slot map built below, and is
                // not first copied into a map of its own. It used to be: every
                // pool row became an owned `String`, an `Rc<str>` and a hash
                // entry, 140,380 of them on the GitPulse corpus, to answer a
                // question the slot map can answer from the borrowed row text.
                // Measured on that corpus (N=5, interleaved, same-binary noise
                // arm, two independent runs) streaming made the incremental
                // `unresolved` span faster in 9 of 10 paired reps, by about
                // 17-20% at the median (0.65-0.70 s against 0.77-0.87 s). The
                // gap in the minimum is not resolvable: one quiet-host run of the
                // noise arm landed below both.

                // Per-row ids, in `resolution.unresolved` order.
                //
                // Two passes, not one. The obvious shape — resolve each row's text
                // to an id as the row is reached, inserting on a miss — makes the
                // pool's inserts arrive in the order the rows happen to mention
                // them, which for a `UNIQUE(text)` index is random order. Measured
                // on the cold self-build, where every one of 46,978 reasons is a
                // miss, that cost 1.55 us an insert against 0.54 us for a ledger
                // row: the index is over 130-byte text, so a random insertion order
                // pays a page split and a string comparison at every level.
                //
                // The first pass therefore only *slots* each row against a distinct
                // text; the second inserts the genuinely new slots in sorted order,
                // which is the order the index wants. Per-row cost is unchanged —
                // one hash of the text either way — and the insert becomes
                // append-mostly.
                //
                // `Rc<str>` so a distinct text is stored once and the map's key is a
                // refcount bump rather than a second copy.
                //
                // Sized at a quarter of the rows as a hint only (140,380 distinct
                // texts over 605,844 rows on the GitPulse corpus), so the map does
                // not rehash its way up from empty; a corpus with more distinct
                // texts than that still grows normally.
                // Resolve `source_file_id` for every unresolved entry first so that
                // incremental writes can fold per-file digests directly from
                // in-memory strings and skip touching `unresolved_texts` for
                // unchanged files.
                let mut source_ids: Vec<u32> = Vec::with_capacity(resolution.unresolved_len());
                {
                    // Consecutive rows overwhelmingly share a source file — the
                    // resolver emits per file — so one remembered path answers
                    // almost every lookup without hashing forty bytes again.
                    let mut last_path: Option<(&str, u32)> = None;
                    for unresolved in resolution.unresolved_iter() {
                        let path = unresolved.source_file;
                        let file_id = match last_path {
                            Some((seen, id)) if seen == path => id,
                            _ => {
                                let id = Self::ensure_path_id_cached(&tx, &mut path_ids, path)?;
                                last_path = Some((path, id));
                                id
                            }
                        };
                        source_ids.push(file_id);
                    }
                }

                // On incremental writes, fold per-file digests directly from
                // in-memory `resolution.unresolved` entries before interning any
                // texts into `unresolved_texts`.
                if scope_by_digest {
                    fresh_unresolved_digests = fold_unresolved_digests(&source_ids, resolution);
                }

                // Global live-row count check via covering indexes (`idx_unresolved_rows_callee`
                // via SQLite's fast `Count` opcode minus `idx_unresolved_rows_closed`),
                // falling back to a per-file live-row count scan only on mismatch.
                let mut unresolved_global_count_matches = false;
                let mut live_unresolved_rows: std::collections::HashMap<u32, u64> =
                    std::collections::HashMap::new();
                if let Some(ref streamed_unresolved) = sidecars.streamed_unresolved {
                    let ledger_table_empty: bool = tx.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM unresolved_rows)",
                        [],
                        |row| row.get(0),
                    )?;
                    let distinct_texts =
                        &streamed_unresolved.analysis_summary().distinct_ledger_texts;
                    let mut text_id_of: std::collections::HashMap<&str, i64> =
                        std::collections::HashMap::with_capacity(distinct_texts.len());
                    if !distinct_texts.is_empty() {
                        if !ledger_table_empty {
                            let mut stmt = tx.prepare("SELECT id, text FROM unresolved_texts")?;
                            let mut rows = stmt.query([])?;
                            while let Some(row) = rows.next()? {
                                let text = row.get_ref(1)?.as_str()?;
                                if let Some(key) = distinct_texts.get(text) {
                                    text_id_of.insert(key.as_str(), row.get(0)?);
                                }
                            }
                        }
                        // `distinct_texts` is a `BTreeSet<String>`, so missing
                        // texts are inserted in strictly sorted order, matching
                        // the non-streaming path's `unresolved_texts.id` order.
                        let insert_text = BoundStmt::prepare(
                            &tx,
                            "INSERT INTO unresolved_texts (text) VALUES (?1)",
                        )?;
                        for text in distinct_texts {
                            if !text_id_of.contains_key(text.as_str()) {
                                insert_text.bind_text(1, text.as_str())?;
                                insert_text.step_done()?;
                                text_id_of.insert(text.as_str(), insert_text.last_insert_rowid());
                            }
                        }
                    }

                    let total_unresolved = streamed_unresolved.total_unresolved();
                    let valid_from = i64::from(gen_id);
                    if ledger_table_empty {
                        let rebuild_ledger_indexes = total_unresolved > 0;
                        if rebuild_ledger_indexes {
                            tx.prepare_cached(UNRESOLVED_INSERT_SQL)?.discard();
                            tx.execute_batch(
                                "DROP INDEX IF EXISTS idx_unresolved_rows_callee;
                                 DROP INDEX IF EXISTS idx_unresolved_rows_live_source;
                                 DROP INDEX IF EXISTS idx_unresolved_rows_source_symbol;",
                            )?;
                        }
                        if total_unresolved > 0 {
                            let insert_stmt = BoundStmt::prepare(&tx, UNRESOLVED_INSERT_SQL)?;
                            let mut reason_scratch = String::new();
                            let mut digest_scratch = String::new();
                            let mut last_path: Option<(String, u32)> = None;
                            let mut sql_err: Option<rusqlite::Error> = None;

                            let stream_res = streamed_unresolved.for_each_chunk(|chunk| {
                                use std::fmt::Write as _;
                                for unresolved in &chunk {
                                    let file_id = match last_path.as_ref() {
                                        Some((seen, id)) if seen == &unresolved.source_file => *id,
                                        _ => match Self::ensure_path_id_cached(
                                            &tx,
                                            &mut path_ids,
                                            &unresolved.source_file,
                                        ) {
                                            Ok(id) => {
                                                last_path =
                                                    Some((unresolved.source_file.clone(), id));
                                                id
                                            }
                                            Err(err) => {
                                                sql_err = Some(err);
                                                return Err("sqlite path_id error".to_string());
                                            }
                                        },
                                    };
                                    reason_scratch.clear();
                                    match unresolved.resolution.as_ref() {
                                        devmap_resolve::model::Resolution::Unresolved {
                                            reason,
                                        } => {
                                            let _ = write!(
                                                reason_scratch,
                                                "Unresolved {{ reason: {reason:?} }}"
                                            );
                                        }
                                        other => {
                                            let _ = write!(reason_scratch, "{other:?}");
                                        }
                                    }
                                    let Some(&reason_id) = text_id_of.get(reason_scratch.as_str())
                                    else {
                                        return Err(format!(
                                            "missing interned reason text for {}",
                                            unresolved.source_file
                                        ));
                                    };
                                    let Some(&class_id) = text_id_of.get(unresolved.class.label())
                                    else {
                                        return Err(format!(
                                            "missing interned class text {}",
                                            unresolved.class.label()
                                        ));
                                    };
                                    let step_res = (|| -> Result<()> {
                                        insert_stmt.bind_i64(1, i64::from(file_id))?;
                                        insert_stmt
                                            .bind_text(2, unresolved.source_symbol.as_str())?;
                                        insert_stmt
                                            .bind_text(3, unresolved.callee_name.as_str())?;
                                        insert_stmt.bind_i64(4, reason_id)?;
                                        insert_stmt.bind_i64(5, class_id)?;
                                        match unresolved.receiver.as_deref() {
                                            Some(receiver) => insert_stmt.bind_text(6, receiver)?,
                                            None => insert_stmt.bind_null(6)?,
                                        }
                                        insert_stmt.bind_i64(7, valid_from)?;
                                        insert_stmt.step_done()
                                    })();
                                    if let Err(err) = step_res {
                                        sql_err = Some(err);
                                        return Err("sqlite unresolved insert error".to_string());
                                    }
                                    absorb_unresolved_digest(
                                        &mut fresh_unresolved_digests,
                                        file_id,
                                        UnresolvedRef::from_unresolved(unresolved),
                                        &mut digest_scratch,
                                    );
                                }
                                Ok(())
                            });
                            drop(insert_stmt);
                            if let Some(err) = sql_err {
                                return Err(err);
                            }
                            stream_res.map_err(refusal)?;
                        }
                        drop(text_id_of);
                        if rebuild_ledger_indexes {
                            tx.execute_batch(crate::schema::MIGRATION_V23_TO_V24)?;
                            tx.execute_batch(crate::schema::MIGRATION_V30_TO_V31)?;
                        }
                        unresolved_changed = total_unresolved > 0;
                    } else {
                        // Non-empty `unresolved_rows` (e.g. `devmap build --full`
                        // against an existing database): diff chunk-by-chunk per
                        // source file so unchanged rows keep their `unresolved_id`
                        // without materializing all rows in RAM.
                        let mut seen_file_ids: std::collections::HashSet<u32> =
                            std::collections::HashSet::new();
                        let mut close_rows: Vec<i64> = Vec::new();
                        let mut inserted_any = false;
                        let insert_stmt = BoundStmt::prepare(&tx, UNRESOLVED_INSERT_SQL)?;
                        let mut reason_scratch = String::new();
                        let mut digest_scratch = String::new();
                        let mut sql_err: Option<rusqlite::Error> = None;

                        let stream_res = streamed_unresolved.for_each_chunk(|chunk| {
                            use std::fmt::Write as _;
                            if chunk.is_empty() {
                                return Ok(());
                            }
                            let mut chunk_source_ids: Vec<u32> = Vec::with_capacity(chunk.len());
                            let mut chunk_reason_ids: Vec<i64> = Vec::with_capacity(chunk.len());
                            let mut chunk_class_ids: Vec<i64> = Vec::with_capacity(chunk.len());
                            let mut chunk_file_set: std::collections::BTreeSet<u32> =
                                std::collections::BTreeSet::new();
                            let mut last_path: Option<(&str, u32)> = None;

                            for unresolved in &chunk {
                                let file_id = match last_path {
                                    Some((seen, id)) if seen == unresolved.source_file.as_str() => {
                                        id
                                    }
                                    _ => match Self::ensure_path_id_cached(
                                        &tx,
                                        &mut path_ids,
                                        &unresolved.source_file,
                                    ) {
                                        Ok(id) => {
                                            last_path = Some((unresolved.source_file.as_str(), id));
                                            id
                                        }
                                        Err(err) => {
                                            sql_err = Some(err);
                                            return Err("sqlite path_id error".to_string());
                                        }
                                    },
                                };
                                seen_file_ids.insert(file_id);
                                chunk_file_set.insert(file_id);
                                chunk_source_ids.push(file_id);
                                reason_scratch.clear();
                                match unresolved.resolution.as_ref() {
                                    devmap_resolve::model::Resolution::Unresolved { reason } => {
                                        let _ = write!(
                                            reason_scratch,
                                            "Unresolved {{ reason: {reason:?} }}"
                                        );
                                    }
                                    other => {
                                        let _ = write!(reason_scratch, "{other:?}");
                                    }
                                }
                                let Some(&reason_id) = text_id_of.get(reason_scratch.as_str())
                                else {
                                    return Err(format!(
                                        "missing interned reason text for {}",
                                        unresolved.source_file
                                    ));
                                };
                                let Some(&class_id) = text_id_of.get(unresolved.class.label())
                                else {
                                    return Err(format!(
                                        "missing interned class text {}",
                                        unresolved.class.label()
                                    ));
                                };
                                chunk_reason_ids.push(reason_id);
                                chunk_class_ids.push(class_id);
                                absorb_unresolved_digest(
                                    &mut fresh_unresolved_digests,
                                    file_id,
                                    UnresolvedRef::from_unresolved(unresolved),
                                    &mut digest_scratch,
                                );
                            }

                            let chunk_identity = |idx: usize| -> Option<UnresolvedTuple<'_>> {
                                let u = &chunk[idx];
                                Some(UnresolvedTuple {
                                    source_file_id: chunk_source_ids[idx],
                                    source_symbol: std::borrow::Cow::Borrowed(
                                        u.source_symbol.as_str(),
                                    ),
                                    callee_name: std::borrow::Cow::Borrowed(u.callee_name.as_str()),
                                    reason_id: chunk_reason_ids[idx],
                                    classification_id: chunk_class_ids[idx],
                                    receiver: u
                                        .receiver
                                        .as_deref()
                                        .map(std::borrow::Cow::Borrowed),
                                })
                            };
                            let mut chunk_matched = vec![false; chunk.len()];
                            let mut chunk_index: Option<(
                                std::collections::HashMap<u64, u32>,
                                Vec<u32>,
                            )> = None;
                            let chunk_files: Vec<u32> = chunk_file_set.into_iter().collect();

                            let diff_res = (|| -> Result<()> {
                                for file_chunk in chunk_files.chunks(SCOPED_IN_CHUNK_SIZE) {
                                    let sql = format!(
                                        "SELECT unresolved_id, source_file_id, source_symbol, callee_name,
                                                reason_id, classification_id, receiver
                                           FROM unresolved_rows
                                          WHERE source_file_id IN ({}) AND valid_to IS NULL",
                                        placeholders(file_chunk.len()),
                                    );
                                    let mut stmt = tx.prepare(&sql)?;
                                    let mut rows = stmt
                                        .query(params_from_iter(file_chunk.iter().copied()))?;
                                    while let Some(row) = rows.next()? {
                                        let unresolved_id: i64 = row.get(0)?;
                                        let live = UnresolvedTuple {
                                            source_file_id: row.get(1)?,
                                            source_symbol: std::borrow::Cow::Owned(row.get(2)?),
                                            callee_name: std::borrow::Cow::Owned(row.get(3)?),
                                            reason_id: row.get(4)?,
                                            classification_id: row.get(5)?,
                                            receiver: row
                                                .get::<_, Option<String>>(6)?
                                                .map(std::borrow::Cow::Owned),
                                        };
                                        let (buckets, chain) = chunk_index.get_or_insert_with(|| {
                                            bucket_identities(chunk.len(), chunk_identity)
                                        });
                                        if !claim_matching_candidate(
                                            buckets,
                                            chain,
                                            &mut chunk_matched,
                                            &live,
                                            chunk_identity,
                                        ) {
                                            close_rows.push(unresolved_id);
                                        }
                                    }
                                }
                                for (idx, matched) in chunk_matched.iter().enumerate() {
                                    if *matched {
                                        continue;
                                    }
                                    let u = &chunk[idx];
                                    insert_stmt.bind_i64(1, i64::from(chunk_source_ids[idx]))?;
                                    insert_stmt.bind_text(2, u.source_symbol.as_str())?;
                                    insert_stmt.bind_text(3, u.callee_name.as_str())?;
                                    insert_stmt.bind_i64(4, chunk_reason_ids[idx])?;
                                    insert_stmt.bind_i64(5, chunk_class_ids[idx])?;
                                    match u.receiver.as_deref() {
                                        Some(receiver) => insert_stmt.bind_text(6, receiver)?,
                                        None => insert_stmt.bind_null(6)?,
                                    }
                                    insert_stmt.bind_i64(7, valid_from)?;
                                    insert_stmt.step_done()?;
                                    inserted_any = true;
                                }
                                Ok(())
                            })();
                            if let Err(err) = diff_res {
                                sql_err = Some(err);
                                return Err("sqlite chunk diff error".to_string());
                            }
                            Ok(())
                        });
                        drop(insert_stmt);
                        drop(text_id_of);
                        if let Some(err) = sql_err {
                            return Err(err);
                        }
                        stream_res.map_err(refusal)?;

                        // Close any open rows belonging to files that produced no
                        // unresolved rows in this generation.
                        {
                            let mut stmt = tx.prepare(
                                "SELECT unresolved_id, source_file_id
                                   FROM unresolved_rows WHERE valid_to IS NULL",
                            )?;
                            let mut rows = stmt.query([])?;
                            while let Some(row) = rows.next()? {
                                let unresolved_id: i64 = row.get(0)?;
                                let source_file_id: u32 = row.get(1)?;
                                if !seen_file_ids.contains(&source_file_id) {
                                    close_rows.push(unresolved_id);
                                }
                            }
                        }
                        let mut close = tx.prepare_cached(
                            "UPDATE unresolved_rows SET valid_to = ?2
                              WHERE unresolved_id = ?1 AND valid_to IS NULL",
                        )?;
                        for unresolved_id in &close_rows {
                            close.execute(params![unresolved_id, gen_id])?;
                        }
                        unresolved_changed = !close_rows.is_empty() || inserted_any;
                    }
                } else {
                    if scoped_resolution_slice {
                        return Err(refusal(
                            "scoped resolution slice cannot fall back to full unresolved diff without full corpus unresolved list",
                        ));
                    }
                    // 12,424 ledger tuples of this repository occur more than once in
                    // one generation (36,600 rows), so this is a multiset too — and
                    // `matched`, one bit a row, is what makes it one.
                    //
                    // The row's identity, as ids.
                    //
                    // Three of its six columns are interned since v22 — the path into
                    // `paths`, the reason and the classification into
                    // `unresolved_texts` — so this resolves each distinct text to its
                    // id once, here, and everything downstream compares integers.
                    //
                    // The reason text stored is `format!("{:?}", resolution)`, once
                    // per distinct value. `Resolution::Unresolved` is almost every
                    // row of a cold DevCouncil build (about 72,000 distinct reasons
                    // across 291,500 rows). Formatting that variant's derive spelling
                    // on every duplicate was about 40 ms of this span. The common
                    // variant is written `Unresolved { reason: {reason:?} }`, which
                    // is what the derive emits, and every other variant still goes
                    // through `{:?}`. A miss inserts the formatted text; a hit
                    // reuses the slot and does not format again.
                    //
                    // Interning against the *persisted* pool, not a fresh one per
                    // write: the id has to mean the same text as it did in the stored
                    // rows this write is about to compare against, so the pool is read
                    // in once and only genuinely new texts are inserted. On this
                    // repository that is 46,978 rows read and, on an incremental build,
                    // a handful written.
                    //
                    // The pool is streamed against the slot map built below, and is
                    // not first copied into a map of its own. It used to be: every
                    // pool row became an owned `String`, an `Rc<str>` and a hash
                    // entry, 140,380 of them on the GitPulse corpus, to answer a
                    // question the slot map can answer from the borrowed row text.
                    // Measured on that corpus (N=5, interleaved, same-binary noise
                    // arm, two independent runs) streaming made the incremental
                    // `unresolved` span faster in 9 of 10 paired reps, by about
                    // 17-20% at the median (0.65-0.70 s against 0.77-0.87 s). The
                    // gap in the minimum is not resolvable: one quiet-host run of the
                    // noise arm landed below both.

                    // Per-row ids, in `resolution.unresolved` order.
                    //
                    // Two passes, not one. The obvious shape — resolve each row's text
                    // to an id as the row is reached, inserting on a miss — makes the
                    // pool's inserts arrive in the order the rows happen to mention
                    // them, which for a `UNIQUE(text)` index is random order. Measured
                    // on the cold self-build, where every one of 46,978 reasons is a
                    // miss, that cost 1.55 us an insert against 0.54 us for a ledger
                    // row: the index is over 130-byte text, so a random insertion order
                    // pays a page split and a string comparison at every level.
                    //
                    // The first pass therefore only *slots* each row against a distinct
                    // text; the second inserts the genuinely new slots in sorted order,
                    // which is the order the index wants. Per-row cost is unchanged —
                    // one hash of the text either way — and the insert becomes
                    // append-mostly.
                    //
                    // `Rc<str>` so a distinct text is stored once and the map's key is a
                    // refcount bump rather than a second copy.
                    //
                    // Sized at a quarter of the rows as a hint only (140,380 distinct
                    // texts over 605,844 rows on the GitPulse corpus), so the map does
                    // not rehash its way up from empty; a corpus with more distinct
                    // texts than that still grows normally.
                    // Resolve `source_file_id` for every unresolved entry first so that
                    // incremental writes can fold per-file digests directly from
                    // in-memory strings and skip touching `unresolved_texts` for
                    // unchanged files.
                    let mut source_ids: Vec<u32> = Vec::with_capacity(resolution.unresolved_len());
                    {
                        // Consecutive rows overwhelmingly share a source file — the
                        // resolver emits per file — so one remembered path answers
                        // almost every lookup without hashing forty bytes again.
                        let mut last_path: Option<(&str, u32)> = None;
                        for unresolved in resolution.unresolved_iter() {
                            let path = unresolved.source_file;
                            let file_id = match last_path {
                                Some((seen, id)) if seen == path => id,
                                _ => {
                                    let id = Self::ensure_path_id_cached(&tx, &mut path_ids, path)?;
                                    last_path = Some((path, id));
                                    id
                                }
                            };
                            source_ids.push(file_id);
                        }
                    }

                    // On incremental writes, fold per-file digests directly from
                    // in-memory `resolution.unresolved` entries before interning any
                    // texts into `unresolved_texts`.
                    if scope_by_digest {
                        fresh_unresolved_digests = fold_unresolved_digests(&source_ids, resolution);
                    }

                    // Global live-row count check via covering indexes (`idx_unresolved_rows_callee`
                    // via SQLite's fast `Count` opcode minus `idx_unresolved_rows_closed`),
                    // falling back to a per-file live-row count scan only on mismatch.
                    let mut unresolved_global_count_matches = false;
                    let mut live_unresolved_rows: std::collections::HashMap<u32, u64> =
                        std::collections::HashMap::new();
                    if scope_by_digest {
                        let expected_live_unresolved: u64 = stored_unresolved_digests
                            .values()
                            .map(|digest| digest.rows)
                            .fold(0u64, u64::saturating_add);
                        let total_unresolved: i64 =
                            tx.query_row("SELECT COUNT(*) FROM unresolved_rows", [], |row| {
                                row.get(0)
                            })?;
                        let closed_unresolved: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM unresolved_rows WHERE valid_to IS NOT NULL",
                            [],
                            |row| row.get(0),
                        )?;
                        let actual_live_unresolved =
                            total_unresolved.saturating_sub(closed_unresolved).max(0) as u64;
                        if actual_live_unresolved == expected_live_unresolved {
                            unresolved_global_count_matches = true;
                        } else {
                            live_unresolved_rows = fresh_unresolved_digests
                                .keys()
                                .map(|file_id| (*file_id, 0))
                                .collect();
                            let mut stmt = tx.prepare(
                                "SELECT source_file_id FROM unresolved_rows WHERE valid_to IS NULL",
                            )?;
                            let mut rows = stmt.query([])?;
                            while let Some(row) = rows.next()? {
                                if let Some(count) =
                                    live_unresolved_rows.get_mut(&row.get::<_, u32>(0)?)
                                {
                                    *count += 1;
                                }
                            }
                        }
                    }
                    let unchanged_unresolved_files: std::collections::HashSet<u32> =
                        if scope_by_digest {
                            fresh_unresolved_digests
                                .iter()
                                .filter(|(file_id, fresh)| {
                                    stored_unresolved_digests.get(*file_id) == Some(*fresh)
                                        && (unresolved_global_count_matches
                                            || live_unresolved_rows.get(*file_id)
                                                == Some(&fresh.rows))
                                })
                                .map(|(file_id, _)| *file_id)
                                .collect()
                        } else {
                            std::collections::HashSet::new()
                        };

                    const UNASSIGNED: i64 = i64::MIN;
                    const UNASSIGNED_SLOT: u32 = u32::MAX;
                    let slot_hint = if scope_by_digest {
                        0
                    } else {
                        resolution.unresolved_len() / 4
                    };
                    let mut slot_of_text: std::collections::HashMap<std::rc::Rc<str>, u32> =
                        std::collections::HashMap::with_capacity(slot_hint);
                    let mut slot_text: Vec<std::rc::Rc<str>> = Vec::new();
                    let mut reason_slots: Vec<u32> =
                        vec![UNASSIGNED_SLOT; resolution.unresolved_len()];
                    let mut class_slots: Vec<u32> =
                        vec![UNASSIGNED_SLOT; resolution.unresolved_len()];
                    {
                        let mut scratch = String::new();
                        let slot_for = |text: &str,
                                        slot_of_text: &mut std::collections::HashMap<
                            std::rc::Rc<str>,
                            u32,
                        >,
                                        slot_text: &mut Vec<std::rc::Rc<str>>|
                         -> Result<u32> {
                            if let Some(slot) = slot_of_text.get(text) {
                                return Ok(*slot);
                            }
                            let slot = u32::try_from(slot_text.len()).map_err(|_| {
                                refusal("unresolved ledger text count exceeds u32 slot capacity")
                            })?;
                            if slot == UNASSIGNED_SLOT {
                                return Err(refusal(
                                    "unresolved ledger text count exceeds u32 slot capacity",
                                ));
                            }
                            let owned: std::rc::Rc<str> = std::rc::Rc::from(text);
                            slot_text.push(std::rc::Rc::clone(&owned));
                            slot_of_text.insert(owned, slot);
                            Ok(slot)
                        };
                        let mut class_memo: Vec<((*const u8, usize), u32)> = Vec::new();
                        let mut by_reason: std::collections::HashMap<std::rc::Rc<str>, u32> =
                            std::collections::HashMap::with_capacity(slot_hint);

                        for (index, unresolved) in resolution.unresolved_iter().enumerate() {
                            if unchanged_unresolved_files.contains(&source_ids[index]) {
                                continue;
                            }
                            use std::fmt::Write as _;
                            let reason_slot = match unresolved.resolution {
                                devmap_resolve::model::Resolution::Unresolved { reason } => {
                                    if let Some(slot) = by_reason.get(reason.as_str()) {
                                        *slot
                                    } else {
                                        scratch.clear();
                                        let _ =
                                            write!(scratch, "Unresolved {{ reason: {reason:?} }}");
                                        let slot =
                                            slot_for(&scratch, &mut slot_of_text, &mut slot_text)?;
                                        by_reason.insert(std::rc::Rc::from(reason.as_str()), slot);
                                        slot
                                    }
                                }
                                other => {
                                    scratch.clear();
                                    let _ = write!(scratch, "{other:?}");
                                    slot_for(&scratch, &mut slot_of_text, &mut slot_text)?
                                }
                            };
                            reason_slots[index] = reason_slot;

                            let label = unresolved.class.label();
                            let key = (label.as_ptr(), label.len());
                            let class_slot = match class_memo.iter().find(|(seen, _)| *seen == key)
                            {
                                Some((_, slot)) => *slot,
                                None => {
                                    let slot = slot_for(label, &mut slot_of_text, &mut slot_text)?;
                                    class_memo.push((key, slot));
                                    slot
                                }
                            };
                            class_slots[index] = class_slot;
                        }
                    }

                    // Look up or insert only the texts belonging to changed files.
                    // On incremental writes with a bounded number of distinct texts,
                    // point-lookup via the `UNIQUE(text)` autoindex avoids scanning
                    // the entire `unresolved_texts` table.
                    let mut slot_ids: Vec<i64> = vec![UNASSIGNED; slot_text.len()];
                    if !slot_text.is_empty() {
                        if scope_by_digest && slot_text.len() <= INCREMENTAL_TEXT_LOOKUP_LIMIT {
                            let mut lookup = tx.prepare_cached(
                                "SELECT id FROM unresolved_texts WHERE text = ?1",
                            )?;
                            for (slot, text) in slot_text.iter().enumerate() {
                                if let Some(id) = lookup
                                    .query_row(params![text.as_ref()], |row| row.get::<_, i64>(0))
                                    .optional()?
                                {
                                    slot_ids[slot] = id;
                                }
                            }
                        } else {
                            let mut stmt = tx.prepare("SELECT id, text FROM unresolved_texts")?;
                            let mut rows = stmt.query([])?;
                            while let Some(row) = rows.next()? {
                                let text = row.get_ref(1)?.as_str()?;
                                if let Some(slot) = slot_of_text.get(text) {
                                    slot_ids[*slot as usize] = row.get(0)?;
                                }
                            }
                        }
                        let mut fresh: Vec<u32> = (0..slot_text.len() as u32)
                            .filter(|slot| slot_ids[*slot as usize] == UNASSIGNED)
                            .collect();
                        fresh.sort_unstable_by(|left, right| {
                            slot_text[*left as usize].cmp(&slot_text[*right as usize])
                        });
                        insert_fresh_texts(&tx, &slot_text, &fresh, &mut slot_ids)?;
                        if slot_ids.contains(&UNASSIGNED) {
                            return Err(refusal(
                                "an interned ledger text has no id after its own insert",
                            ));
                        }
                    }
                    let reason_ids: Vec<i64> = reason_slots
                        .iter()
                        .map(|&slot| {
                            if slot == UNASSIGNED_SLOT {
                                UNASSIGNED
                            } else {
                                slot_ids[slot as usize]
                            }
                        })
                        .collect();
                    let class_ids: Vec<i64> = class_slots
                        .iter()
                        .map(|&slot| {
                            if slot == UNASSIGNED_SLOT {
                                UNASSIGNED
                            } else {
                                slot_ids[slot as usize]
                            }
                        })
                        .collect();

                    let unresolved_tuple = |index: usize| -> UnresolvedTuple<'_> {
                        unresolved_tuple_at(index, &source_ids, &reason_ids, &class_ids, resolution)
                    };

                    // One closure for the bucketing and the search, for the reason the
                    // edge pass names: the two must agree about which indexes are
                    // offered, not only about what an identity is.
                    let ledger_identity = |index: usize| -> Option<UnresolvedTuple<'_>> {
                        if unchanged_unresolved_files.contains(&source_ids[index]) {
                            return None;
                        }
                        Some(unresolved_tuple(index))
                    };
                    // Built on the first live row that reaches the comparison, not
                    // ahead of it.
                    let mut ledger_index: Option<(std::collections::HashMap<u64, u32>, Vec<u32>)> =
                        None;
                    let mut ledger_matched: Vec<bool> = source_ids
                        .iter()
                        .map(|file_id| unchanged_unresolved_files.contains(file_id))
                        .collect();

                    let mut close_rows: Vec<i64> = Vec::new();
                    {
                        let mut process_unresolved_row = |row: &rusqlite::Row<'_>| -> Result<()> {
                            let source_file_id: u32 = row.get(1)?;
                            if unchanged_unresolved_files.contains(&source_file_id) {
                                return Ok(());
                            }
                            let unresolved_id: i64 = row.get(0)?;
                            let live = UnresolvedTuple {
                                source_file_id,
                                source_symbol: std::borrow::Cow::Owned(row.get(2)?),
                                callee_name: std::borrow::Cow::Owned(row.get(3)?),
                                reason_id: row.get(4)?,
                                classification_id: row.get(5)?,
                                receiver: row
                                    .get::<_, Option<String>>(6)?
                                    .map(std::borrow::Cow::Owned),
                            };
                            let (ledger_buckets, ledger_chain) =
                                ledger_index.get_or_insert_with(|| {
                                    bucket_identities(resolution.unresolved_len(), ledger_identity)
                                });
                            let still_valid = claim_matching_candidate(
                                ledger_buckets,
                                ledger_chain,
                                &mut ledger_matched,
                                &live,
                                ledger_identity,
                            );
                            if !still_valid {
                                close_rows.push(unresolved_id);
                            }
                            Ok(())
                        };
                        if scope_by_digest && unresolved_global_count_matches {
                            let (changed_live_files, total_stored_live_files) =
                                select_changed_live_files(
                                    &stored_unresolved_digests,
                                    &unchanged_unresolved_files,
                                );
                            if changed_live_files.is_empty() {
                                // Every previously-live unresolved file is unchanged.
                            } else if should_use_full_scan(
                                changed_live_files.len(),
                                total_stored_live_files,
                            ) {
                                let mut stmt = tx.prepare(
                                "SELECT unresolved_id, source_file_id, source_symbol, callee_name,
                                    reason_id, classification_id, receiver
                             FROM unresolved_rows WHERE valid_to IS NULL",
                            )?;
                                let mut rows = stmt.query([])?;
                                while let Some(row) = rows.next()? {
                                    process_unresolved_row(row)?;
                                }
                            } else {
                                for chunk in changed_live_files.chunks(SCOPED_IN_CHUNK_SIZE) {
                                    let sql = format!(
                                "SELECT unresolved_id, source_file_id, source_symbol, callee_name,
                                        reason_id, classification_id, receiver
                                 FROM unresolved_rows
                                 WHERE source_file_id IN ({}) AND valid_to IS NULL",
                                placeholders(chunk.len()),
                            );
                                    let mut stmt = tx.prepare(&sql)?;
                                    let mut rows =
                                        stmt.query(params_from_iter(chunk.iter().copied()))?;
                                    while let Some(row) = rows.next()? {
                                        process_unresolved_row(row)?;
                                    }
                                }
                            }
                        } else {
                            let mut stmt = tx.prepare(
                                "SELECT unresolved_id, source_file_id, source_symbol, callee_name,
                                reason_id, classification_id, receiver
                         FROM unresolved_rows WHERE valid_to IS NULL",
                            )?;
                            let mut rows = stmt.query([])?;
                            while let Some(row) = rows.next()? {
                                process_unresolved_row(row)?;
                            }
                        }
                    }
                    let mut close = tx.prepare_cached(
                        "UPDATE unresolved_rows SET valid_to = ?2
                  WHERE unresolved_id = ?1 AND valid_to IS NULL",
                    )?;
                    for unresolved_id in &close_rows {
                        close.execute(params![unresolved_id, gen_id])?;
                    }
                    // One prepared statement for the whole ledger. A repository of this
                    // size produces tens of thousands of unresolved calls per
                    // generation, and re-preparing the INSERT for each one cost seconds
                    // of the build — the self-build gate caught it as a regression the
                    // moment this table landed.
                    //
                    // One row per execute, deliberately, after multi-row batching was
                    // tried here and removed.
                    //
                    // The theory was that 180,679 executes of a cached statement pay
                    // 180,679 VDBE step/reset cycles that batches of 128 would amortise.
                    // Measured, in isolation, on the cold self-build: `persist:write`
                    // 0.4576 s at one row per statement against 0.4568 s at 128
                    // (min-of-4, interleaved) — no difference, with the ledger pass
                    // itself marginally worse batched. The insert's cost is b-tree page
                    // writes, not statement dispatch, which is also why dropping the
                    // two unread indexes on this table moved it 2.3x and batching moved
                    // it nothing.
                    //
                    // Not kept "in case it helps later". A batch has to build its SQL
                    // for a varying arity and bind positionally by hand, so a
                    // miscounted chunk or a transposed bind writes a wrong ledger with
                    // no error — and the varying-arity remainder statement is a new
                    // cache key every build, evicting one of the sixteen slots
                    // rusqlite's LRU has and this write already fills eleven of.
                    //
                    // Measured a second time at the size that matters, because the
                    // self-build's 180,679 rows are a third of a large repository's
                    // ledger. A 64-row `INSERT ... VALUES (...), (...)` chunk was
                    // restored for a while (ce71cae2) and A/B'd against this loop on
                    // the frozen GitPulse corpus (605,844 unresolved rows), a build
                    // of one commit with the chunk path switched off at runtime,
                    // interleaved, N=5, with a same-binary noise arm:
                    //
                    //   cold `unresolved` span, min / median  chunked 3.726 / 4.097 s
                    //                                         same binary again 3.762 / 3.896 s
                    //                                         single-row   2.574 / 2.894 s
                    //
                    // Single-row was faster than chunked in 5 of 5 paired reps, by
                    // 23-38% (ratios 0.77 0.69 0.70 0.70 0.62). The noise floor is the
                    // two chunked arms against each other: 1% apart on the minimum,
                    // and up to 17% apart in a single paired rep (0.83-1.03), so the
                    // worst single-row rep still beats the best noise rep. Whole cold
                    // `persist:write` min was 4.94 s against 6.50 s and 6.44 s. The
                    // mechanism is inferred, not measured: a 64-row statement binds
                    // 448 parameters through a `Vec<&dyn ToSql>` and an intermediate
                    // tuple vector per chunk, and an earlier sampling profile (not
                    // re-run) put 44% of the main thread's cold samples in the
                    // chunked `sqlite3_step`. Batching
                    // is neutral on a small table and a loss on a large one, and the
                    // loop below stays one row per execute.
                    // A cold ledger is an empty table. Rows arrive in resolution
                    // order, so maintaining `idx_unresolved_rows_callee` during the
                    // insert is a random write into that index. Building it once
                    // over the rows already written is one sort. The 2026-10-07
                    // measurement on `MIGRATION_V23_TO_V24` put the difference at
                    // 378 ms with the index against 263 ms without, and 42–88 ms to
                    // create the index afterwards. The create stays inside this
                    // charge: moving it into `commit` would shrink the span without
                    // doing less work.
                    //
                    // Only when the table is empty and this write has rows to
                    // insert. An incremental write would rebuild every retained row
                    // to add a handful, and a write that inserts nothing must leave
                    // the index schema creation already installed.
                    //
                    // The cold insert binds with `sqlite3_bind_text64` and
                    // `SQLITE_STATIC`, not rusqlite's `ToSql`. `ToSql` copies every
                    // string (`SQLITE_TRANSIENT`) and builds a parameter slice per
                    // row. The bytes bound here are the resolution's own strings,
                    // which outlive `sqlite3_step`, and the length is passed so an
                    // embedded NUL is stored whole. A cached statement is discarded
                    // before the index drop: rusqlite does not reprepare when SQLite
                    // reports a schema change, and a statement planned while the
                    // index existed would skip it on the next incremental insert.
                    // `defer_foreign_keys` is not set. Turning it off before COMMIT
                    // skips the check. The three foreign keys stay on, and
                    // `MIGRATION_V23_TO_V24` still runs before this charge ends.
                    drop(close);
                    let inserting = ledger_matched.iter().any(|kept| !*kept);
                    let ledger_table_empty: bool = tx.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM unresolved_rows)",
                        [],
                        |row| row.get(0),
                    )?;
                    let rebuild_ledger_indexes = inserting && ledger_table_empty;
                    let insert_rows = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
                        if !inserting {
                            return Ok(());
                        }
                        if rebuild_ledger_indexes {
                            tx.prepare_cached(UNRESOLVED_INSERT_SQL)?.discard();
                            tx.execute_batch(
                                "DROP INDEX IF EXISTS idx_unresolved_rows_callee;
                         DROP INDEX IF EXISTS idx_unresolved_rows_live_source;
                         DROP INDEX IF EXISTS idx_unresolved_rows_source_symbol;",
                            )?;
                        }
                        write_unresolved_rows(
                            tx,
                            &ledger_matched,
                            &source_ids,
                            &reason_ids,
                            &class_ids,
                            resolution,
                            gen_id,
                        )?;
                        if rebuild_ledger_indexes {
                            tx.execute_batch(crate::schema::MIGRATION_V23_TO_V24)?;
                            tx.execute_batch(crate::schema::MIGRATION_V30_TO_V31)?;
                        }
                        Ok(())
                    };
                    unresolved_changed = !close_rows.is_empty() || inserting;
                    if !scope_by_digest && !source_ids.is_empty() {
                        std::thread::scope(|scope| {
                            // `Scope::spawn` panics when the OS refuses the thread.
                            // `spawn_scoped` returns that refusal, which is the same
                            // contract as the payload workers above: keep the write.
                            let worker = std::thread::Builder::new()
                                .name("devmap-ledger-digest".to_string())
                                .spawn_scoped(scope, || {
                                    fold_unresolved_digests(&source_ids, resolution)
                                });
                            match worker {
                                Ok(handle) => {
                                    let inserted = insert_rows(&tx);
                                    fresh_unresolved_digests = handle
                                        .join()
                                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                                    inserted
                                }
                                Err(_) => {
                                    let inserted = insert_rows(&tx);
                                    fresh_unresolved_digests =
                                        fold_unresolved_digests(&source_ids, resolution);
                                    inserted
                                }
                            }
                        })?;
                    } else {
                        insert_rows(&tx)?;
                    }
                } // end else (!streamed_unresolved)
            } // end if !used_scoped_unresolved_digests
        }

        {
            let _dead_charge = charge(&mut spent.dead);
            let mut carried_dead = false;
            if scope_by_digest
                && !edges_changed
                && !unresolved_changed
                && !files_membership_changed
                && fresh_cmp.dead_inputs_unchanged
                && coverage_gaps_unchanged
                && packages_unchanged
            {
                if let Some(prev) = prev_gen {
                    let prev_dead_count: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM generation_dead_symbols WHERE generation_id = ?1",
                        params![prev],
                        |row| row.get(0),
                    )?;
                    let fresh_paths: std::collections::HashSet<&str> =
                        fresh.iter().map(|e| e.file_path.as_str()).collect();
                    if prev_dead_count as usize == analysis.dead_symbols.len()
                        && dead_symbols_match_prev_for_files(
                            &tx,
                            prev,
                            &analysis.dead_symbols,
                            &fresh_paths,
                        )?
                    {
                        tx.execute(
                            "INSERT INTO generation_dead_symbols
                             (generation_id, ordinal, file_path, symbol_name, confidence, is_exempt,
                              exemption_reason, evidence_sites, evidence_path, evidence_byte,
                              test_reachability, test_caller_count)
                             SELECT ?1, ordinal, file_path, symbol_name, confidence, is_exempt,
                                    exemption_reason, evidence_sites, evidence_path, evidence_byte,
                                    test_reachability, test_caller_count
                               FROM generation_dead_symbols WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        fast_path_stats.dead_symbols_carried = true;
                        carried_dead = true;
                    }
                }
            }
            if !carried_dead {
                let mut insert_dead = tx.prepare_cached(
                    "INSERT INTO generation_dead_symbols
                     (generation_id, ordinal, file_path, symbol_name, confidence, is_exempt,
                      exemption_reason, evidence_sites, evidence_path, evidence_byte,
                      test_reachability, test_caller_count)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?;
                for (ordinal, dead) in analysis.dead_symbols.iter().enumerate() {
                    let ordinal = u32::try_from(ordinal).map_err(|_| {
                        refusal("dead-symbol row count exceeds SQLite generation ordinal capacity")
                    })?;
                    let evidence = dead.evidence.as_ref();
                    insert_dead.execute(params![
                        gen_id,
                        ordinal,
                        dead.file_path,
                        dead.symbol_name,
                        confidence_millis(dead.confidence) as f64 / 1000.0,
                        dead.is_exempt as i32,
                        dead.exemption_reason,
                        evidence.map(|evidence| evidence.sites),
                        evidence.and_then(|evidence| evidence.first_path.as_deref()),
                        evidence.and_then(|evidence| evidence.first_byte),
                        dead.test_reachability.map(|r| r.as_str()),
                        dead.test_caller_count,
                    ])?;
                }
            }
        }

        // What the *next* build scopes by.
        //
        // Written for every file that has at least one row in either relation,
        // which is exactly the set that can have live rows after this write: a
        // live row is either one this build re-derived and kept or one it just
        // inserted, and both come from `resolution`. A file with no fresh rows
        // therefore needs no digest — it has none of either relation left, and
        // the next build reads its absence as "compare it" and finds nothing.
        //
        // Deleted paths are covered by the same statement rather than exempted
        // from it. `edge_ids` is `None` for every edge touching one, so a
        // deleted file contributes to no digest, is absent from this table, and
        // its stored rows are compared and closed on the next build exactly as
        // they are on this one.
        //
        // Row-per-file, not row-per-relation-per-file: the two digests share a
        // key and are read together by the one query above, and splitting them
        // would double a table whose whole purpose is to be cheap to read.
        fast_path_stats.scoped_digests = used_scoped_edge_digests && used_scoped_unresolved_digests;
        {
            let _charge = charge(&mut spent.digests);
            let mut close = tx.prepare_cached(
                "UPDATE digest_rows SET valid_to = ?2 WHERE row_id = ?1 AND valid_to IS NULL",
            )?;
            let mut insert = tx.prepare_cached(
                "INSERT INTO digest_rows
                 (file_id, edge_rows, edge_lo, edge_hi,
                  unresolved_rows, unresolved_lo, unresolved_hi, valid_from)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            if used_scoped_edge_digests && used_scoped_unresolved_digests {
                for &file_id in &scoped_file_ids {
                    let edges = fresh_edge_digests
                        .get(&file_id)
                        .copied()
                        .unwrap_or_default();
                    let unresolved = fresh_unresolved_digests
                        .get(&file_id)
                        .copied()
                        .unwrap_or_default();
                    if edges.rows == 0 && unresolved.rows == 0 {
                        if let Some((row_id, _, _)) = open_digests.get(&file_id) {
                            close.execute(params![row_id, gen_id])?;
                        }
                        continue;
                    }
                    if let Some((row_id, open_edges, open_unresolved)) = open_digests.get(&file_id)
                    {
                        if *open_edges == edges && *open_unresolved == unresolved {
                            continue;
                        }
                        close.execute(params![row_id, gen_id])?;
                    }
                    let [edge_rows, edge_lo, edge_hi] = edges.to_columns();
                    let [unresolved_rows, unresolved_lo, unresolved_hi] = unresolved.to_columns();
                    insert.execute(params![
                        file_id,
                        edge_rows,
                        edge_lo,
                        edge_hi,
                        unresolved_rows,
                        unresolved_lo,
                        unresolved_hi,
                        gen_id,
                    ])?;
                }
            } else {
                // Ordered by file id: the rows' ids are handed out by insertion
                // order, and a store written twice from one input must hold the
                // same rows whatever order a hash map happened to visit them in.
                let mut digests: BTreeMap<u32, (RowSetDigest, RowSetDigest)> = BTreeMap::new();
                if used_scoped_edge_digests {
                    for (&file_id, &digest) in &stored_edge_digests {
                        if !scoped_file_ids.contains(&file_id) && digest.rows > 0 {
                            digests.entry(file_id).or_default().0 = digest;
                        }
                    }
                }
                for (file_id, digest) in &fresh_edge_digests {
                    digests.entry(*file_id).or_default().0 = *digest;
                }
                if used_scoped_unresolved_digests {
                    for (&file_id, &digest) in &stored_unresolved_digests {
                        if !scoped_file_ids.contains(&file_id) && digest.rows > 0 {
                            digests.entry(file_id).or_default().1 = digest;
                        }
                    }
                }
                for (file_id, digest) in &fresh_unresolved_digests {
                    digests.entry(*file_id).or_default().1 = *digest;
                }
                // The delta against the open rows: a file whose digest is what it
                // was keeps its row and costs nothing, a changed one closes its row
                // and opens another, and an open row for a file with no digest this
                // build (it has none of either relation left) is closed.
                for (file_id, (row_id, _, _)) in &open_digests {
                    if !digests.contains_key(file_id) {
                        close.execute(params![row_id, gen_id])?;
                    }
                }
                for (file_id, (edges, unresolved)) in &digests {
                    if let Some((row_id, open_edges, open_unresolved)) = open_digests.get(file_id) {
                        if open_edges == edges && open_unresolved == unresolved {
                            continue;
                        }
                        close.execute(params![row_id, gen_id])?;
                    }
                    let [edge_rows, edge_lo, edge_hi] = edges.to_columns();
                    let [unresolved_rows, unresolved_lo, unresolved_hi] = unresolved.to_columns();
                    insert.execute(params![
                        file_id,
                        edge_rows,
                        edge_lo,
                        edge_hi,
                        unresolved_rows,
                        unresolved_lo,
                        unresolved_hi,
                        gen_id,
                    ])?;
                }
            }
        }

        // The history row is written inside the generation's own transaction.
        // A build is therefore never observable without its history entry, and
        // a rolled-back generation leaves no phantom row behind.
        let history_charge = charge(&mut spent.history);
        let symbols: i64 = tx.query_row(
            "SELECT COUNT(*) FROM generation_nodes WHERE generation_id = ?1",
            params![gen_id],
            |row| row.get(0),
        )?;
        let edges: i64 = if used_scoped_edge_digests {
            i64::from(edge_ord)
        } else {
            tx.query_row(
                "SELECT COUNT(*) FROM generation_edges WHERE generation_id = ?1",
                params![gen_id],
                |row| row.get(0),
            )?
        };
        let files: i64 = tx.query_row(
            "SELECT COUNT(*) FROM generation_files WHERE generation_id = ?1",
            params![gen_id],
            |row| row.get(0),
        )?;
        // "Confident" and "ambiguous" are the two tiers a reader acts on:
        // an exempt symbol is one liveness could not rule out, so counting it
        // as confidently dead is exactly the dishonesty D6 removed.
        //
        // The 0.4 tier is not only `only_ambiguous_callers`: an unresolved
        // namesake veto lands at the same confidence with a different reason,
        // and coverage-capped findings sit below 0.9 too. Counting anything
        // under the extracted floor as `dead_confident` inflated the history
        // trend with unconfirmed rows.
        let dead_confident = analysis
            .dead_symbols
            .iter()
            .filter(|dead| !dead.is_exempt && dead.confidence >= 0.9)
            .count() as i64;
        let dead_ambiguous = analysis
            .dead_symbols
            .iter()
            .filter(|dead| !dead.is_exempt && dead.confidence < 0.9)
            .count() as i64;
        // S-2: both of these are counted over the generation's own rows, like
        // `files`/`symbols`/`edges` above, and not over `extractions`.
        //
        // `extractions` is the slice this *write* carried. On an incremental
        // build that is the handful of edited files, while `files` beside it is
        // `COUNT(*)` over the whole generation — a partial numerator against a
        // whole denominator, in the one table whose entire purpose is the
        // trend. A one-line edit in a twelve-language tree wrote
        // `languages_covered: 1, parse_failed: 0` next to the real file count,
        // so `devmap history` showed the repository shedding eleven languages
        // and repairing every parse failure on each incremental build, then
        // regaining both on the next cold one.
        let languages_covered: i64 = tx.query_row(
            "SELECT COUNT(DISTINCT language) FROM generation_files WHERE generation_id = ?1",
            params![gen_id],
            |row| row.get(0),
        )?;
        // K5 / Optimization: Eliminate O(N) full-view JSON deserialization.
        // On whole-tree builds, count canonical failures directly from in-memory extractions.
        // On incremental builds, track delta from prev_gen's build_history plus modified/deleted files.
        let parse_failed: i64 = match prev_gen.filter(|_| !full_rewrite) {
            None => extractions.iter().filter(|e| e.is_parse_failure()).count() as i64,
            Some(prev_id) => {
                let prev_count: Option<i64> = tx
                    .query_row(
                        "SELECT parse_failed FROM build_history WHERE generation_id = ?1",
                        params![prev_id],
                        |row| row.get(0),
                    )
                    .optional()?;

                if let Some(prev_failures) = prev_count {
                    // Check whether any modified or deleted file was a parse failure in prev_gen
                    let mut retired_failures = 0i64;
                    let mut check_paths = std::collections::HashSet::new();
                    for p in &opts.affected_paths {
                        check_paths.insert(p.as_str());
                    }
                    for p in &opts.deleted_paths {
                        check_paths.insert(p.as_str());
                    }
                    for e in &fresh {
                        check_paths.insert(e.file_path.as_str());
                    }

                    if !check_paths.is_empty() {
                        let mut prev_stmt = tx.prepare_cached(
                            "SELECT f.parse_outcome_json, f.engine_json
                         FROM generation_files f
                         JOIN paths p ON p.id = f.file_id
                         WHERE f.generation_id = ?1 AND p.path = ?2",
                        )?;
                        for path in check_paths {
                            if let Some((p_json, e_json)) = prev_stmt
                                .query_row(params![prev_id, path], |row| {
                                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                                })
                                .optional()?
                            {
                                let (outcome, engine) =
                                    decode_stored_outcome(path, &p_json, &e_json)?;
                                if stored_is_parse_failure(&outcome, &engine) {
                                    retired_failures += 1;
                                }
                            }
                        }
                    }

                    // Count failures in fresh extractions
                    let fresh_failures =
                        fresh.iter().filter(|e| e.is_parse_failure()).count() as i64;
                    (prev_failures - retired_failures + fresh_failures).max(0)
                } else {
                    // Fallback: fast query filtering only rows containing '{"Failed":'
                    let mut stmt = tx.prepare(
                        "SELECT p.path, f.parse_outcome_json, f.engine_json
                     FROM generation_files f
                     JOIN paths p ON p.id = f.file_id
                     WHERE f.generation_id = ?1 AND f.parse_outcome_json LIKE '{\"Failed\":%'",
                    )?;
                    let rows = stmt.query_map(params![gen_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    })?;
                    let mut count = 0i64;
                    for row in rows {
                        let (path, parse_json, engine_json) = row?;
                        let (outcome, engine) =
                            decode_stored_outcome(&path, &parse_json, &engine_json)?;
                        if stored_is_parse_failure(&outcome, &engine) {
                            count += 1;
                        }
                    }
                    count
                }
            }
        };
        Self::scrub_secret_values(&tx)?;
        let page_count: i64 = tx.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = tx.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        let build_ms = opts
            .build_started
            .map(|started| i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX));

        let boundary_cfg = opts
            .repo_root
            .as_deref()
            .map(|root| std::path::Path::new(root).join(".devcouncil/boundaries.toml"))
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| devmap_analyze::BoundaryConfig::from_toml(&text).ok());
        let arch_min_conf = boundary_cfg
            .as_ref()
            .and_then(|cfg| cfg.defaults.min_confidence)
            .unwrap_or(devmap_analyze::DEFAULT_SUBSYSTEM_MIN_CONFIDENCE);
        let package_roots: Vec<String> = opts
            .package_manifests
            .as_ref()
            .map(|manifests| {
                manifests
                    .non_root_packages()
                    .into_iter()
                    .map(|pkg| pkg.root_dir.clone())
                    .filter(|dir| !dir.is_empty() && dir != ".")
                    .collect()
            })
            .unwrap_or_default();
        let arch_ctx = devmap_analyze::ArchContext {
            granularity: boundary_cfg
                .as_ref()
                .and_then(|cfg| cfg.defaults.granularity)
                .unwrap_or_default(),
            package_roots,
            subsystem_layers: arch_subsystem_layers,
            layer_ranks: arch_layer_ranks,
            default_layer_checks: boundary_cfg
                .as_ref()
                .and_then(|cfg| cfg.defaults.default_layer_checks)
                .unwrap_or(true),
        };
        let mut live_edges_for_scoped: Option<Vec<ResolvedEdge>> = None;
        let mut live_unresolved_for_scoped: Option<Vec<UnresolvedReference>> = None;

        let (subsystem_cycles_total, boundary_violations_total, cross_subsystem_edges_total) = {
            let carried_arch_history = if fast_path_stats.architecture_carried
                && boundary_cfg.is_none()
                && packages_unchanged
            {
                if let Some(prev) = prev_gen {
                    tx.query_row(
                        "SELECT subsystem_cycles, boundary_violations, cross_subsystem_edges
                           FROM build_history WHERE generation_id = ?1",
                        params![prev],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .optional()?
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(counts) = carried_arch_history {
                counts
            } else {
                let arch_summary = if scoped_resolution_slice {
                    if live_edges_for_scoped.is_none() {
                        live_edges_for_scoped =
                            Some(Self::load_live_resolved_edges_in_tx(&tx, &kind_labels)?);
                    }
                    devmap_analyze::analyze_architecture_with_context(
                        live_edges_for_scoped.as_deref().unwrap_or(&[]),
                        boundary_cfg.as_ref(),
                        arch_min_conf,
                        usize::MAX,
                        &arch_ctx,
                    )
                } else {
                    devmap_analyze::analyze_architecture_with_context_view(
                        resolution,
                        boundary_cfg.as_ref(),
                        arch_min_conf,
                        usize::MAX,
                        &arch_ctx,
                    )
                };
                (
                    arch_summary.subsystem_cycles_total as i64,
                    arch_summary.boundary_violations_total as i64,
                    arch_summary.cross_subsystem_edges_total as i64,
                )
            }
        };

        tx.execute(
            "INSERT OR REPLACE INTO build_history
             (generation_id, built_at, head_sha, files, symbols, edges,
              dead_confident, dead_ambiguous, parse_failed, languages_covered,
              build_ms, db_bytes,
              subsystem_cycles, boundary_violations, cross_subsystem_edges)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                gen_id,
                now,
                head_sha,
                files,
                symbols,
                edges,
                dead_confident,
                dead_ambiguous,
                parse_failed,
                languages_covered,
                build_ms,
                page_count.saturating_mul(page_size),
                subsystem_cycles_total,
                boundary_violations_total,
                cross_subsystem_edges_total,
            ],
        )?;
        // Retention is by row count, not by surviving generation: history must
        // outlive the graphs it describes or it cannot show a trend.
        tx.execute(
            "DELETE FROM build_history WHERE generation_id NOT IN
             (SELECT generation_id FROM build_history ORDER BY built_at DESC, generation_id DESC LIMIT ?1)",
            params![BUILD_HISTORY_RETENTION as i64],
        )?;
        drop(history_charge);

        // Persist the precomputed GenerationEdges binary snapshot and
        // per-generation status summary atomically inside the commit
        // transaction so cold CLI reads decode one blob/row without scanning
        // `generation_edges` or `generation_nodes`.
        {
            let edge_snapshot_charge = charge(&mut spent.edges);
            let patched_snapshot: Option<(Vec<u8>, usize, usize)> = if scope_by_digest {
                prev_gen.and_then(|prev| {
                    let prev_blob = tx
                        .query_row(
                            "SELECT format_version, snapshot_blob
                               FROM generation_edge_snapshots
                              WHERE generation_id = ?1",
                            params![prev],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                        )
                        .optional()
                        .ok()
                        .flatten()
                        .filter(|(ver, _)| {
                            *ver == i64::from(crate::edge_index::EDGE_SNAPSHOT_FORMAT_VERSION)
                        })
                        .map(|(_, blob)| blob)?;
                    if !edges_changed {
                        let (blob, mismatches) =
                            crate::edge_index::GenerationEdges::patch_snapshot_header_generation(
                                &prev_blob,
                                prev,
                                gen_id,
                                edge_ord as usize,
                            )
                            .ok()?;
                        Some((blob, edge_ord as usize, mismatches))
                    } else if changed_edge_source_paths.len() * 2 < member_files.len() {
                        let prev_edges = crate::edge_index::GenerationEdges::decode_snapshot(
                            &prev_blob, prev, None,
                        )
                        .ok()?;
                        let affected_refs: std::collections::HashSet<&str> =
                            changed_edge_source_paths
                                .iter()
                                .map(String::as_str)
                                .collect();
                        let deleted_refs: std::collections::HashSet<&str> =
                            deleted.iter().map(String::as_str).collect();
                        let mut replacements: Vec<crate::edge_index::PatchEdge<'_>> = Vec::new();
                        for edge in resolution.edges_iter() {
                            if !deleted.is_empty()
                                && (deleted.contains(edge.source_file)
                                    || deleted.contains(edge.target_file))
                            {
                                continue;
                            }
                            if !affected_refs.contains(edge.source_file) {
                                continue;
                            }
                            replacements.push(crate::edge_index::PatchEdge {
                                source_file: edge.source_file,
                                target_file: edge.target_file,
                                source_symbol: edge.source_symbol,
                                target_symbol: edge.target_symbol,
                                kind_label: kind_labels[&edge.edge_kind].as_str(),
                                confidence: edge.confidence.persist_real(),
                                resolution_label: edge
                                    .resolution
                                    .map(crate::edge_index::resolution_kind_label),
                            });
                        }
                        let patched = prev_edges
                            .patch_files(gen_id, &affected_refs, &deleted_refs, &replacements)
                            .ok()?;
                        if patched.len() != edge_ord as usize {
                            return None;
                        }
                        let mismatches = patched.confidence_mismatches();
                        let blob = patched.encode_snapshot(gen_id).ok()?;
                        Some((blob, patched.len(), mismatches))
                    } else {
                        None
                    }
                })
            } else {
                None
            };

            let (snapshot_blob, snapshot_edge_len, snapshot_confidence_mismatches) =
                if let Some((blob, len, mismatches)) = patched_snapshot {
                    fast_path_stats.edge_snapshot_patched = true;
                    (blob, len, mismatches)
                } else if scoped_resolution_slice {
                    let mut snapshot_builder =
                        crate::edge_index::GenerationEdgesBuilder::with_capacity(edge_ord as usize);
                    let mut stmt = tx.prepare(
                        "SELECT sp.path, tp.path, e.source_symbol, e.target_symbol,
                                e.edge_kind, e.confidence, e.resolution
                           FROM edge_rows e
                           JOIN paths sp ON sp.id = e.source_file_id
                           JOIN paths tp ON tp.id = e.target_file_id
                          WHERE e.valid_to IS NULL
                          ORDER BY e.edge_id",
                    )?;
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        let source_file: String = row.get(0)?;
                        let target_file: String = row.get(1)?;
                        let source_symbol: String = row.get(2)?;
                        let target_symbol: String = row.get(3)?;
                        let kind_label: String = row.get(4)?;
                        let confidence: f64 = row.get(5)?;
                        let res_label: Option<String> = row.get(6)?;
                        let sf = snapshot_builder.intern_file(&source_file);
                        let tf = snapshot_builder.intern_file(&target_file);
                        snapshot_builder
                            .push_ranked(
                                sf,
                                tf,
                                &source_symbol,
                                &target_symbol,
                                &kind_label,
                                confidence,
                                res_label.as_deref(),
                            )
                            .map_err(|err| refusal(err.to_string()))?;
                    }
                    let edge_index = snapshot_builder
                        .finish_with_stored_evidence(None, crate::edge_index::EdgeOrder::ReadOrder)
                        .map_err(|err| refusal(err.to_string()))?
                        .with_generation(gen_id);
                    let blob = edge_index.encode_snapshot(gen_id).map_err(refusal)?;
                    (blob, edge_index.len(), edge_index.confidence_mismatches())
                } else {
                    let mut snapshot_builder =
                        crate::edge_index::GenerationEdgesBuilder::with_capacity(edge_ord as usize);
                    for (index, edge) in resolution.edges_iter().enumerate() {
                        let skip = if !edge_ids.is_empty() {
                            edge_ids[index].is_none()
                        } else {
                            !deleted.is_empty()
                                && (deleted.contains(edge.source_file)
                                    || deleted.contains(edge.target_file))
                        };
                        if skip {
                            continue;
                        }
                        let sf = snapshot_builder.intern_file(edge.source_file);
                        let tf = snapshot_builder.intern_file(edge.target_file);
                        let kind_label = kind_labels[&edge.edge_kind].as_str();
                        let res_label = edge
                            .resolution
                            .map(crate::edge_index::resolution_kind_label);
                        snapshot_builder
                            .push_ranked(
                                sf,
                                tf,
                                edge.source_symbol,
                                edge.target_symbol,
                                kind_label,
                                edge.confidence.persist_real(),
                                res_label,
                            )
                            .map_err(|err| refusal(err.to_string()))?;
                    }
                    let edge_index = snapshot_builder
                        .finish_with_stored_evidence(None, crate::edge_index::EdgeOrder::ReadOrder)
                        .map_err(|err| refusal(err.to_string()))?
                        .with_generation(gen_id);
                    let edge_len = edge_index.len();
                    let mismatches = edge_index.confidence_mismatches();
                    let blob = edge_index.encode_snapshot(gen_id).map_err(refusal)?;
                    drop(edge_index);
                    (blob, edge_len, mismatches)
                };
            tx.execute(
                "INSERT OR REPLACE INTO generation_edge_snapshots
                 (generation_id, format_version, edge_count, snapshot_blob)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    gen_id,
                    i64::from(crate::edge_index::EDGE_SNAPSHOT_FORMAT_VERSION),
                    i64::try_from(snapshot_edge_len).unwrap_or(i64::MAX),
                    snapshot_blob,
                ],
            )?;
            drop(snapshot_blob);
            drop(edge_snapshot_charge);

            let _summary_charge = charge(&mut spent.history);
            let unconverted_payloads: i64 = tx.query_row(
                "SELECT COUNT(*) FROM file_payloads
                  WHERE typeof(extraction_json) <> 'blob' OR entry_wiring_json IS NULL",
                [],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO generation_status_summary
                 (generation_id, node_count, edge_count, edge_confidence_mismatches, payload_encoding_clean)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    gen_id,
                    symbols,
                    edges,
                    i64::try_from(snapshot_confidence_mismatches).unwrap_or(i64::MAX),
                    i64::from(unconverted_payloads == 0),
                ],
            )?;

            // Persist the precomputed per-generation symbol-name, file-metadata,
            // and bounded unattributed-site summary snapshot atomically inside
            // the commit transaction.
            let extractions_cover_all = extractions
                .iter()
                .filter(|ext| !deleted.contains(&ext.file_path))
                .count()
                == member_files.len();

            let mut carried_summary_snapshot = false;
            if scope_by_digest
                && !unresolved_changed
                && !files_membership_changed
                && fresh_cmp.summary_inputs_unchanged
                && packages_unchanged
            {
                if let Some(prev) = prev_gen {
                    let prev_summary_blob = tx
                        .query_row(
                            "SELECT format_version, snapshot_blob
                               FROM generation_summary_snapshots
                              WHERE generation_id = ?1",
                            params![prev],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                        )
                        .optional()?
                        .filter(|(ver, _)| {
                            *ver == i64::from(
                                crate::summary_snapshot::SUMMARY_SNAPSHOT_FORMAT_VERSION,
                            )
                        })
                        .map(|(_, blob)| blob);
                    if let Some(prev_blob) = prev_summary_blob {
                        if let Ok(new_blob) =
                            crate::summary_snapshot::GenerationSummarySnapshot::patch_snapshot_header_generation(
                                &prev_blob, prev, gen_id,
                            )
                        {
                            tx.execute(
                                "INSERT OR REPLACE INTO generation_scoped_attribution_buckets
                                 (generation_id, scope_kind, scope_id, callee_name, sites_json, overflow_count)
                                 SELECT ?1, scope_kind, scope_id, callee_name, sites_json, overflow_count
                                   FROM generation_scoped_attribution_buckets
                                  WHERE generation_id = ?2",
                                params![gen_id, prev],
                            )?;
                            tx.execute(
                                "INSERT OR REPLACE INTO generation_summary_snapshots
                                 (generation_id, format_version, snapshot_blob)
                                 VALUES (?1, ?2, ?3)",
                                params![
                                    gen_id,
                                    i64::from(
                                        crate::summary_snapshot::SUMMARY_SNAPSHOT_FORMAT_VERSION
                                    ),
                                    new_blob,
                                ],
                            )?;
                            fast_path_stats.summary_snapshot_carried = true;
                            carried_summary_snapshot = true;
                        }
                    }
                }
            }

            let mut live_file_inputs_opt: Option<Vec<crate::summary_snapshot::SummaryFileInput>> =
                None;
            if !carried_summary_snapshot {
                let (live_file_inputs, live_symbol_names) = if extractions_cover_all {
                    let mut files = Vec::with_capacity(member_files.len());
                    let mut sym_names = std::collections::BTreeSet::new();
                    for ext in extractions {
                        if deleted.contains(&ext.file_path) {
                            continue;
                        }
                        let display_language = if ext.language == "c" {
                            devmap_extract::model::code_language_of(&ext.language, &ext.engine)
                                .to_string()
                        } else {
                            ext.language.clone()
                        };
                        files.push(crate::summary_snapshot::SummaryFileInput {
                            path: ext.file_path.clone(),
                            language: ext.language.clone(),
                            display_language,
                            is_clean: matches!(
                                ext.parse_outcome,
                                devmap_extract::model::ParseOutcome::Clean
                            ),
                            is_call_blind: devmap_extract::model::is_call_blind(
                                &ext.language,
                                &ext.engine,
                                &ext.parse_outcome,
                            ),
                        });
                        for sym in &ext.symbols {
                            sym_names.insert(sym.name.clone());
                        }
                    }
                    (files, sym_names)
                } else {
                    let prev_summary = prev_gen.and_then(|pg| {
                        tx.query_row(
                            "SELECT format_version, snapshot_blob
                           FROM generation_summary_snapshots
                          WHERE generation_id = ?1",
                            params![pg],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                        )
                        .optional()
                        .ok()
                        .flatten()
                        .filter(|(ver, _)| {
                            *ver == i64::from(
                                crate::summary_snapshot::SUMMARY_SNAPSHOT_FORMAT_VERSION,
                            )
                        })
                        .and_then(|(_, blob)| {
                            crate::summary_snapshot::GenerationSummarySnapshot::decode_snapshot(
                                &blob, pg,
                            )
                            .ok()
                        })
                    });
                    let files = if let Some(prev) = prev_summary {
                        let mut out = Vec::with_capacity(member_files.len());
                        for (path, meta) in prev.iter_live_files() {
                            if carry.contains(path) {
                                out.push(crate::summary_snapshot::SummaryFileInput {
                                    path: path.to_string(),
                                    language: meta.language.to_string(),
                                    display_language: meta.display_language.to_string(),
                                    is_clean: meta.is_clean,
                                    is_call_blind: meta.is_call_blind,
                                });
                            }
                        }
                        for ext in &fresh {
                            let display_language = if ext.language == "c" {
                                devmap_extract::model::code_language_of(&ext.language, &ext.engine)
                                    .to_string()
                            } else {
                                ext.language.clone()
                            };
                            out.push(crate::summary_snapshot::SummaryFileInput {
                                path: ext.file_path.clone(),
                                language: ext.language.clone(),
                                display_language,
                                is_clean: matches!(
                                    ext.parse_outcome,
                                    devmap_extract::model::ParseOutcome::Clean
                                ),
                                is_call_blind: devmap_extract::model::is_call_blind(
                                    &ext.language,
                                    &ext.engine,
                                    &ext.parse_outcome,
                                ),
                            });
                        }
                        out
                    } else {
                        let mut out = Vec::with_capacity(member_files.len());
                        let mut stmt = tx.prepare(
                            "SELECT p.path, fp.language, fp.engine_json, fp.parse_outcome_json
                           FROM file_rows r
                           JOIN paths p ON p.id = r.file_id
                           JOIN file_payloads fp ON fp.payload_id = r.payload_id
                          WHERE r.valid_to IS NULL",
                        )?;
                        let mut rows = stmt.query([])?;
                        while let Some(row) = rows.next()? {
                            let path: String = row.get(0)?;
                            let language: String = row.get(1)?;
                            let engine_json: String = row.get(2)?;
                            let outcome_json: String = row.get(3)?;
                            let engine: devmap_extract::model::ExtractionEngine =
                                serde_json::from_str(&engine_json).map_err(|err| {
                                    refusal(format!(
                                        "could not decode engine_json for {path}: {err}"
                                    ))
                                })?;
                            let parse_outcome: devmap_extract::model::ParseOutcome =
                                serde_json::from_str(&outcome_json).map_err(|err| {
                                    refusal(format!(
                                        "could not decode parse_outcome_json for {path}: {err}"
                                    ))
                                })?;
                            let display_language = if language == "c" {
                                devmap_extract::model::code_language_of(&language, &engine)
                                    .to_string()
                            } else {
                                language.clone()
                            };
                            let is_clean =
                                matches!(parse_outcome, devmap_extract::model::ParseOutcome::Clean);
                            let is_call_blind = devmap_extract::model::is_call_blind(
                                &language,
                                &engine,
                                &parse_outcome,
                            );
                            out.push(crate::summary_snapshot::SummaryFileInput {
                                path,
                                language,
                                display_language,
                                is_clean,
                                is_call_blind,
                            });
                        }
                        out
                    };
                    let mut sym_names = std::collections::BTreeSet::new();
                    let mut stmt = tx.prepare(
                        "SELECT DISTINCT n.name
                       FROM file_rows r
                       JOIN payload_nodes n ON n.payload_id = r.payload_id
                      WHERE r.valid_to IS NULL",
                    )?;
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        sym_names.insert(row.get::<_, String>(0)?);
                    }
                    (files, sym_names)
                };
                if scoped_resolution_slice && live_unresolved_for_scoped.is_none() {
                    live_unresolved_for_scoped = Some(Self::load_live_unresolved_in_tx(&tx)?);
                }
                if let Some(ref streamed_unresolved) = sidecars.streamed_unresolved {
                    let live_sym_refs: std::collections::HashSet<&str> =
                        live_symbol_names.iter().map(String::as_str).collect();
                    let mut scoped_builder =
                        crate::scoped_attribution::ScopedAttributionStreamBuilder::new(
                            &live_sym_refs,
                            opts.package_manifests.as_ref(),
                        );
                    let mut summary_builder =
                        crate::summary_snapshot::GenerationSummarySnapshotBuilder::new(
                            gen_id,
                            live_file_inputs,
                            live_symbol_names.clone(),
                        );
                    let mut insert_bucket = tx.prepare(
                        "INSERT OR REPLACE INTO generation_scoped_attribution_buckets
                         (generation_id, scope_kind, scope_id, callee_name, sites_json, overflow_count)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )?;
                    let mut sql_err: Option<rusqlite::Error> = None;
                    let stream_res = streamed_unresolved.for_each_chunk(|chunk| {
                        let file_buckets = scoped_builder.push_chunk(&chunk);
                        for (key, bucket) in &file_buckets {
                            let sites_json =
                                serde_json::to_string(&bucket.sites).map_err(|err| {
                                    format!(
                                        "could not encode scoped attribution bucket sites: {err}"
                                    )
                                })?;
                            if let Err(err) = insert_bucket.execute(params![
                                gen_id,
                                key.scope_kind.as_str(),
                                key.scope_id,
                                key.callee_name,
                                sites_json,
                                i64::from(bucket.overflow_count),
                            ]) {
                                sql_err = Some(err);
                                return Err("sqlite scoped bucket insert error".to_string());
                            }
                        }
                        drop(file_buckets);
                        for u in &chunk {
                            summary_builder.push_site(
                                crate::summary_snapshot::SummaryUnresolvedInput {
                                    source_file: u.source_file.as_str(),
                                    source_symbol: u.source_symbol.as_str(),
                                    callee_name: u.callee_name.as_str(),
                                    receiver: u.receiver.as_deref(),
                                    is_explained: u.class.is_explained(),
                                },
                            );
                        }
                        Ok(())
                    });
                    if let Some(err) = sql_err {
                        return Err(err);
                    }
                    stream_res.map_err(refusal)?;
                    let outer_buckets = scoped_builder.finish();
                    for (key, bucket) in &outer_buckets {
                        let sites_json = serde_json::to_string(&bucket.sites).map_err(|err| {
                            refusal(format!(
                                "could not encode scoped attribution bucket sites: {err}"
                            ))
                        })?;
                        insert_bucket.execute(params![
                            gen_id,
                            key.scope_kind.as_str(),
                            key.scope_id,
                            key.callee_name,
                            sites_json,
                            i64::from(bucket.overflow_count),
                        ])?;
                    }
                    drop(outer_buckets);
                    drop(insert_bucket);
                    drop(live_sym_refs);
                    drop(live_symbol_names);

                    let summary_snapshot = summary_builder.finish().map_err(refusal)?;
                    let summary_blob = summary_snapshot.encode_snapshot().map_err(refusal)?;
                    drop(summary_snapshot);
                    tx.execute(
                        "INSERT OR REPLACE INTO generation_summary_snapshots
                     (generation_id, format_version, snapshot_blob)
                     VALUES (?1, ?2, ?3)",
                        params![
                            gen_id,
                            i64::from(crate::summary_snapshot::SUMMARY_SNAPSHOT_FORMAT_VERSION),
                            summary_blob,
                        ],
                    )?;
                    drop(summary_blob);
                } else {
                    let live_sym_refs: std::collections::HashSet<&str> =
                        live_symbol_names.iter().map(String::as_str).collect();
                    let scoped_buckets = if scoped_resolution_slice {
                        crate::scoped_attribution::build_scoped_attribution_buckets(
                            live_unresolved_for_scoped.as_deref().unwrap_or(&[]),
                            &live_sym_refs,
                            opts.package_manifests.as_ref(),
                        )
                    } else {
                        crate::scoped_attribution::build_scoped_attribution_buckets_view(
                            resolution,
                            &live_sym_refs,
                            opts.package_manifests.as_ref(),
                        )
                    };
                    if !scoped_buckets.is_empty() {
                        let mut insert_bucket = tx.prepare(
                            "INSERT OR REPLACE INTO generation_scoped_attribution_buckets
                             (generation_id, scope_kind, scope_id, callee_name, sites_json, overflow_count)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        )?;
                        for (key, bucket) in &scoped_buckets {
                            let sites_json =
                                serde_json::to_string(&bucket.sites).map_err(|err| {
                                    refusal(format!(
                                        "scoped attribution sites serialization failed: {err}"
                                    ))
                                })?;
                            insert_bucket.execute(params![
                                gen_id,
                                key.scope_kind.as_str(),
                                key.scope_id,
                                key.callee_name,
                                sites_json,
                                i64::from(bucket.overflow_count),
                            ])?;
                        }
                    }
                    let unresolved_inputs: Vec<crate::summary_snapshot::SummaryUnresolvedInput<'_>> =
                        if scoped_resolution_slice {
                        live_unresolved_for_scoped
                            .as_deref()
                            .unwrap_or(&[])
                            .iter()
                            .map(|u| crate::summary_snapshot::SummaryUnresolvedInput {
                                source_file: u.source_file.as_str(),
                                source_symbol: u.source_symbol.as_str(),
                                callee_name: u.callee_name.as_str(),
                                receiver: u.receiver.as_deref(),
                                is_explained: u.class.is_explained(),
                            })
                            .collect()
                    } else {
                        resolution
                            .unresolved_iter()
                            .map(|u| crate::summary_snapshot::SummaryUnresolvedInput {
                                source_file: u.source_file,
                                source_symbol: u.source_symbol,
                                callee_name: u.callee_name,
                                receiver: u.receiver,
                                is_explained: u.class.is_explained(),
                            })
                            .collect()
                    };
                let summary_snapshot = crate::summary_snapshot::GenerationSummarySnapshot::build(
                    gen_id,
                    &live_file_inputs,
                    live_symbol_names,
                    &unresolved_inputs,
                )
                .map_err(refusal)?;
                let summary_blob = summary_snapshot.encode_snapshot().map_err(refusal)?;
                tx.execute(
                    "INSERT OR REPLACE INTO generation_summary_snapshots
                 (generation_id, format_version, snapshot_blob)
                 VALUES (?1, ?2, ?3)",
                        params![
                            gen_id,
                            i64::from(crate::summary_snapshot::SUMMARY_SNAPSHOT_FORMAT_VERSION),
                            summary_blob,
                        ],
                    )?;
                    drop(summary_blob);
                    live_file_inputs_opt = Some(live_file_inputs);
                }
            } // end if !carried_summary_snapshot

            // v44: Persist precomputed graph-intelligence summary tables
            // (`generation_intel_meta`, `generation_god_nodes`,
            // `generation_import_cycles`, `generation_file_coupling`) so
            // `diagnostics` and `intel` read pre-aggregated rows in O(k).
            let mut carried_intel = false;
            if scope_by_digest
                && !edges_changed
                && !files_membership_changed
                && fresh_cmp.symbol_sizes_unchanged
            {
                if let Some(prev) = prev_gen {
                    let has_prev_intel: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM generation_intel_meta WHERE generation_id = ?1)",
                        params![prev],
                        |row| row.get(0),
                    )?;
                    if has_prev_intel {
                        tx.execute(
                            "INSERT INTO generation_god_nodes
                             (generation_id, file_id, id, degree, fan_in, fan_out, body_nodes, byte_span)
                             SELECT ?1, file_id, id, degree, fan_in, fan_out, body_nodes, byte_span
                               FROM generation_god_nodes WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        tx.execute(
                            "INSERT OR REPLACE INTO generation_import_cycles
                             (generation_id, ordinal, length, nodes_json)
                             SELECT ?1, ordinal, length, nodes_json
                               FROM generation_import_cycles WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        tx.execute(
                            "INSERT OR REPLACE INTO generation_file_coupling
                             (generation_id, path, fan_in, call_fan_in, symbol_count, total_body_nodes, total_symbol_bytes)
                             SELECT ?1, path, fan_in, call_fan_in, symbol_count, total_body_nodes, total_symbol_bytes
                               FROM generation_file_coupling WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        tx.execute(
                            "INSERT OR REPLACE INTO generation_intel_meta
                             (generation_id, god_nodes_total, import_cycles_total, file_coupling_total)
                             SELECT ?1, god_nodes_total, import_cycles_total, file_coupling_total
                               FROM generation_intel_meta WHERE generation_id = ?2",
                            params![gen_id, prev],
                        )?;
                        fast_path_stats.intel_carried = true;
                        carried_intel = true;
                    }
                }
            }
            if !carried_intel {
                let precomputed = if let Some(precomputed) = opts.precomputed_intel {
                    precomputed
                } else {
                    let live_symbol_sizes: Vec<devmap_analyze::SymbolSizeRecord> =
                        if extractions_cover_all {
                            let mut records = Vec::new();
                            for ext in extractions {
                                if deleted.contains(&ext.file_path) {
                                    continue;
                                }
                                for symbol in &ext.symbols {
                                    if symbol.kind == devmap_extract::model::SymbolKind::File {
                                        continue;
                                    }
                                    records.push(devmap_analyze::SymbolSizeRecord {
                                        file_path: ext.file_path.clone(),
                                        symbol_name: symbol.name.clone(),
                                        qualified_name: symbol.qualified_name.clone(),
                                        kind: symbol.kind,
                                        span_start: symbol.span.start_byte,
                                        span_end: symbol.span.end_byte,
                                        is_exported: symbol.is_exported,
                                        body_nodes: symbol.body_signature.map(|sig| sig.nodes),
                                    });
                                }
                            }
                            records
                        } else {
                            let mut records = Vec::new();
                            let mut stmt = tx.prepare(
                            "SELECT p.path, n.name, n.qualified_name, n.kind, n.span_start, n.span_end,
                                    n.is_exported, n.body_nodes
                               FROM file_rows r
                               JOIN payload_nodes n ON n.payload_id = r.payload_id
                               JOIN paths p ON p.id = r.file_id
                              WHERE r.valid_to IS NULL
                                AND n.kind != 'File'",
                        )?;
                            let mut rows = stmt.query([])?;
                            while let Some(row) = rows.next()? {
                                let path: String = row.get(0)?;
                                let name: String = row.get(1)?;
                                let qn: String = row.get(2)?;
                                let kind_str: String = row.get(3)?;
                                let Some(kind) =
                                    devmap_extract::model::SymbolKind::from_persisted(&kind_str)
                                else {
                                    continue;
                                };
                                if kind == devmap_extract::model::SymbolKind::File {
                                    continue;
                                }
                                let start: i64 = row.get(4)?;
                                let end: i64 = row.get(5)?;
                                let (span_start, span_end) =
                                    crate::db::checked_span(&path, &name, start, end)?;
                                let is_exported: i64 = row.get(6)?;
                                let body_nodes: Option<i64> = row.get(7)?;
                                records.push(devmap_analyze::SymbolSizeRecord {
                                    file_path: path,
                                    symbol_name: name,
                                    qualified_name: qn,
                                    kind,
                                    span_start,
                                    span_end,
                                    is_exported: is_exported != 0,
                                    body_nodes: body_nodes.and_then(|v| u32::try_from(v).ok()),
                                });
                            }
                            records
                        };
                    let known_files_owned: Vec<String>;
                    let known_files_set: std::collections::BTreeSet<&str> = if let Some(
                        ref inputs,
                    ) =
                        live_file_inputs_opt
                    {
                        inputs.iter().map(|f| f.path.as_str()).collect()
                    } else if extractions_cover_all {
                        extractions
                            .iter()
                            .filter(|ext| !deleted.contains(&ext.file_path))
                            .map(|ext| ext.file_path.as_str())
                            .collect()
                    } else {
                        let mut paths_out = Vec::with_capacity(member_files.len());
                        let mut stmt = tx.prepare(
                            "SELECT p.path FROM file_rows r JOIN paths p ON p.id = r.file_id WHERE r.valid_to IS NULL",
                        )?;
                        let mut rows = stmt.query([])?;
                        while let Some(row) = rows.next()? {
                            paths_out.push(row.get::<_, String>(0)?);
                        }
                        known_files_owned = paths_out;
                        known_files_owned.iter().map(String::as_str).collect()
                    };
                    if scoped_resolution_slice {
                        if live_edges_for_scoped.is_none() {
                            live_edges_for_scoped =
                                Some(Self::load_live_resolved_edges_in_tx(&tx, &kind_labels)?);
                        }
                        devmap_analyze::compute_precomputed_intel(
                            live_edges_for_scoped.as_deref().unwrap_or(&[]),
                            &known_files_set,
                            &live_symbol_sizes,
                        )
                    } else {
                        devmap_analyze::compute_precomputed_intel_view(
                            resolution,
                            &known_files_set,
                            &live_symbol_sizes,
                        )
                    }
                };
                {
                    let mut insert_god = tx.prepare(
                        "INSERT INTO generation_god_nodes
                     (generation_id, file_id, id, degree, fan_in, fan_out, body_nodes, byte_span)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )?;
                    for node in &precomputed.god_nodes {
                        let file_id = Self::ensure_path_id_cached(&tx, &mut path_ids, &node.path)?;
                        insert_god.execute(params![
                            gen_id,
                            i64::from(file_id),
                            node.id,
                            i64::from(node.degree),
                            i64::from(node.fan_in),
                            i64::from(node.fan_out),
                            node.body_nodes.map(i64::from),
                            node.byte_span.map(|b| i64::try_from(b).unwrap_or(i64::MAX)),
                        ])?;
                    }
                }
                {
                    let mut insert_cycle = tx.prepare(
                        "INSERT OR REPLACE INTO generation_import_cycles
                     (generation_id, ordinal, length, nodes_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    )?;
                    for (ordinal, cycle) in precomputed.circular_imports.iter().enumerate() {
                        let nodes_json = serde_json::to_string(&cycle.nodes).map_err(|err| {
                            refusal(format!("could not serialize import cycle nodes: {err}"))
                        })?;
                        insert_cycle.execute(params![
                            gen_id,
                            i64::try_from(ordinal).unwrap_or(i64::MAX),
                            i64::try_from(cycle.length).unwrap_or(i64::MAX),
                            nodes_json,
                        ])?;
                    }
                }
                {
                    let mut insert_coupling = tx.prepare(
                    "INSERT OR REPLACE INTO generation_file_coupling
                     (generation_id, path, fan_in, call_fan_in, symbol_count, total_body_nodes, total_symbol_bytes)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                    for rec in &precomputed.file_coupling {
                        insert_coupling.execute(params![
                            gen_id,
                            rec.path,
                            i64::from(rec.fan_in),
                            i64::from(rec.call_fan_in),
                            rec.symbol_count
                                .map(|c| i64::try_from(c).unwrap_or(i64::MAX)),
                            rec.total_body_nodes
                                .map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
                            rec.total_symbol_bytes
                                .map(|b| i64::try_from(b).unwrap_or(i64::MAX)),
                        ])?;
                    }
                }
                tx.execute(
                    "INSERT OR REPLACE INTO generation_intel_meta
                 (generation_id, god_nodes_total, import_cycles_total, file_coupling_total)
                 VALUES (?1, ?2, ?3, ?4)",
                    params![
                        gen_id,
                        i64::try_from(precomputed.god_nodes.len()).unwrap_or(i64::MAX),
                        i64::try_from(precomputed.circular_imports.len()).unwrap_or(i64::MAX),
                        i64::try_from(precomputed.file_coupling.len()).unwrap_or(i64::MAX),
                    ],
                )?;
                drop(precomputed);
            } // end if !carried_intel
        }

        if let Some(manifests) = opts.package_manifests.as_ref() {
            let mut carried_packages = false;
            if scope_by_digest && packages_unchanged {
                if let Some(prev) = prev_gen {
                    tx.execute(
                        "INSERT INTO generation_packages
                         (generation_id, package_id, name, ecosystem, root_dir, manifest_path, is_root)
                         SELECT ?1, package_id, name, ecosystem, root_dir, manifest_path, is_root
                           FROM generation_packages WHERE generation_id = ?2",
                        params![gen_id, prev],
                    )?;
                    tx.execute(
                        "INSERT INTO generation_package_members
                         (generation_id, package_id, member_prefix)
                         SELECT ?1, package_id, member_prefix
                           FROM generation_package_members WHERE generation_id = ?2",
                        params![gen_id, prev],
                    )?;
                    tx.execute(
                        "INSERT INTO generation_package_deps
                         (generation_id, package_id, target_name, target_package_id, dep_kind)
                         SELECT ?1, package_id, target_name, target_package_id, dep_kind
                           FROM generation_package_deps WHERE generation_id = ?2",
                        params![gen_id, prev],
                    )?;
                    fast_path_stats.packages_carried = true;
                    carried_packages = true;
                }
            }
            if !carried_packages {
                let mut insert_pkg = tx.prepare(
                    "INSERT INTO generation_packages
                 (generation_id, package_id, name, ecosystem, root_dir, manifest_path, is_root)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                let mut insert_member = tx.prepare(
                    "INSERT INTO generation_package_members
                 (generation_id, package_id, member_prefix)
                 VALUES (?1, ?2, ?3)",
                )?;
                let mut insert_dep = tx.prepare(
                    "INSERT INTO generation_package_deps
                 (generation_id, package_id, target_name, target_package_id, dep_kind)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for pkg in &manifests.packages {
                    insert_pkg.execute(params![
                        gen_id,
                        pkg.package_id,
                        pkg.name,
                        pkg.ecosystem,
                        pkg.root_dir,
                        pkg.manifest_path,
                        i32::from(pkg.is_root),
                    ])?;
                    for prefix in &pkg.member_prefixes {
                        insert_member.execute(params![gen_id, pkg.package_id, prefix])?;
                    }
                    for dep in &pkg.dependencies {
                        insert_dep.execute(params![
                            gen_id,
                            pkg.package_id,
                            dep.target_name,
                            dep.target_package_id,
                            dep.kind,
                        ])?;
                    }
                }
            }
        }

        let staged_resolver_sidecar = self
            .stage_delta_resolver_sidecar(
                opts.delta_state.as_ref(),
                sidecars.resolver_snapshot_file.as_deref(),
            )
            .map_err(refusal)?;

        Self::persist_delta_state_in_tx(
            &tx,
            gen_id,
            &mut path_ids,
            resolution,
            opts.delta_state.as_ref(),
            staged_resolver_sidecar.as_ref().map(|s| s.sha256_hex()),
            sidecars.resolver_snapshot_file.as_deref(),
            sidecars.streamed_delta_file_state.as_deref(),
            &opts.deleted_paths,
        )?;

        {
            let _charge = charge(&mut spent.commit);
            tx.commit()?;
        }
        if let Some(staged_sidecar) = staged_resolver_sidecar {
            staged_sidecar.commit().map_err(refusal)?;
        } else if opts.delta_state.is_none() {
            // `Some` with neither a snapshot nor a patch means the resolver did
            // not change: the committed metadata still binds this sidecar's digest.
            self.remove_delta_resolver_sidecar_if_present();
        }
        if let Ok(mut guard) = self.last_persist_stats.lock() {
            *guard = Some(fast_path_stats);
        }
        Ok(gen_id)
    }

    /// Streams pre-serialized `file_payloads`, `payload_nodes`, FTS tables,
    /// `payload_clone_blocks`, `payload_literals`, `payload_routes`, and
    /// `payload_route_sites` sequentially out of a [`crate::payload_stage::PayloadStagingDb`]
    /// into the active generation commit transaction with O(1) memory overhead.
    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn write_staged_payloads_tx(
        tx: &rusqlite::Transaction<'_>,
        stage: &crate::payload_stage::PayloadStagingDb,
        gen_id: u32,
        full_rewrite: bool,
        carry: &std::collections::HashSet<String>,
        deleted: &std::collections::HashSet<String>,
        open_rows: &std::collections::HashMap<u32, (i64, i64)>,
        path_ids: &mut std::collections::HashMap<String, u32>,
        member_files: &mut std::collections::HashSet<u32>,
        spent: &mut WriteBreakdown,
    ) -> Result<()> {
        struct StagedCursor<'s, T, F> {
            rows: rusqlite::Rows<'s>,
            peeked: Option<(i64, T)>,
            decode: F,
        }
        impl<'s, T, F> StagedCursor<'s, T, F>
        where
            F: FnMut(&rusqlite::Row<'_>) -> Result<(i64, T)>,
        {
            fn new(mut rows: rusqlite::Rows<'s>, mut decode: F) -> Result<Self> {
                let peeked = match rows.next()? {
                    Some(row) => Some(decode(row)?),
                    None => None,
                };
                Ok(Self {
                    rows,
                    peeked,
                    decode,
                })
            }

            fn advance(&mut self) -> Result<()> {
                self.peeked = match self.rows.next()? {
                    Some(row) => Some((self.decode)(row)?),
                    None => None,
                };
                Ok(())
            }

            fn next_for_ord(&mut self, ord: i64) -> Result<Option<T>> {
                while let Some((row_ord, _)) = self.peeked.as_ref() {
                    if *row_ord < ord {
                        self.advance()?;
                    } else {
                        break;
                    }
                }
                if let Some((row_ord, _)) = self.peeked.as_ref() {
                    if *row_ord == ord {
                        let (_, val) = self.peeked.take().unwrap();
                        self.advance()?;
                        return Ok(Some(val));
                    }
                }
                Ok(None)
            }

            fn skip_ord(&mut self, ord: i64) -> Result<()> {
                while let Some((row_ord, _)) = self.peeked.as_ref() {
                    if *row_ord <= ord {
                        self.advance()?;
                    } else {
                        break;
                    }
                }
                Ok(())
            }
        }

        let rebuild_literals_index = {
            let _charge = charge(&mut spent.literals);
            let mut skip_paths: std::collections::HashSet<String> = deleted.clone();
            if !full_rewrite {
                skip_paths.extend(carry.iter().cloned());
            }
            let inserting_literals = stage.has_insertable_literals_excluding(&skip_paths)?;
            if inserting_literals {
                let literals_table_empty: bool = tx.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM payload_literals)",
                    [],
                    |row| row.get(0),
                )?;
                if literals_table_empty {
                    tx.prepare_cached(LITERAL_INSERT_SQL)?.discard();
                    tx.execute_batch("DROP INDEX IF EXISTS idx_payload_literals_value")?;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };

        let loop_result = (|| -> Result<()> {
            let stage_conn = stage.connection();
            let mut payloads_stmt = stage_conn.prepare(
                "SELECT ord, file_path, content_hash, language, grammar_version, analyzer_version,
                        parse_outcome_json, engine_json, extraction_frame, entry_wiring_json,
                        payload_digest, route_sites_bytes, symbol_count, route_count,
                        clone_block_count
                   FROM staged_payloads
                  ORDER BY ord",
            )?;
            let mut nodes_stmt = stage_conn.prepare(
                "SELECT ord, ord_in_file, name, qualified_name, kind, span_start, span_end,
                        is_exported, body_exact, body_structural, body_nodes, body_sketch,
                        ask_name, ask_qname, ask_doc, ask_body
                   FROM staged_nodes",
            )?;
            let mut blocks_stmt = stage_conn.prepare(
                "SELECT ord, ord_in_file, owner_name, owner_qualified_name, block_kind,
                        span_start, span_end, body_exact, body_structural, body_nodes, body_sketch
                   FROM staged_clone_blocks",
            )?;
            let mut literals_stmt = stage_conn.prepare(
                "SELECT ord, line, span_start, value, qualified_name, symbol_name
                   FROM staged_literals",
            )?;
            let mut routes_stmt = stage_conn.prepare(
                "SELECT ord, ord_in_file, node_id, path_pattern, http_method, framework,
                        span_start, span_end, middleware_json
                   FROM staged_routes",
            )?;
            let mut sites_stmt = stage_conn.prepare(
                "SELECT ord, ord_in_file, line, url, verb, response_var, keys_json,
                        unreadable_count
                   FROM staged_route_sites",
            )?;

            let mut nodes_cursor = StagedCursor::new(nodes_stmt.query([])?, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i32>(7)?,
                        row.get::<_, Option<i64>>(8)?,
                        row.get::<_, Option<i64>>(9)?,
                        row.get::<_, Option<i64>>(10)?,
                        row.get::<_, Option<Vec<u8>>>(11)?,
                        row.get::<_, String>(12)?,
                        row.get::<_, String>(13)?,
                        row.get::<_, String>(14)?,
                        row.get::<_, Option<String>>(15)?,
                    ),
                ))
            })?;
            let mut blocks_cursor = StagedCursor::new(blocks_stmt.query([])?, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, i64>(9)?,
                        row.get::<_, Option<Vec<u8>>>(10)?,
                    ),
                ))
            })?;
            let mut literals_cursor = StagedCursor::new(literals_stmt.query([])?, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ),
                ))
            })?;
            let mut routes_cursor = StagedCursor::new(routes_stmt.query([])?, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, Option<String>>(8)?,
                    ),
                ))
            })?;
            let mut sites_cursor = StagedCursor::new(sites_stmt.query([])?, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, i64>(7)?,
                    ),
                ))
            })?;

            let mut fts_chunk: Vec<(i64, String, String)> = Vec::with_capacity(FTS_CHUNK_SIZE);
            let mut ask_fts_chunk: Vec<(i64, String, String, String)> =
                Vec::with_capacity(FTS_CHUNK_SIZE);
            let mut ask_body_fts_chunk: Vec<(i64, String)> = Vec::with_capacity(FTS_CHUNK_SIZE);

            let mut payload_rows = payloads_stmt.query([])?;
            while let Some(row) = payload_rows.next()? {
                let ord: i64 = row.get(0)?;
                let file_path: String = row.get(1)?;
                if (!full_rewrite && carry.contains(&file_path)) || deleted.contains(&file_path) {
                    nodes_cursor.skip_ord(ord)?;
                    blocks_cursor.skip_ord(ord)?;
                    literals_cursor.skip_ord(ord)?;
                    routes_cursor.skip_ord(ord)?;
                    sites_cursor.skip_ord(ord)?;
                    continue;
                }
                let content_hash: i64 = row.get(2)?;
                let language: String = row.get(3)?;
                let grammar_version: String = row.get(4)?;
                let analyzer_version: String = row.get(5)?;
                let parse_outcome_json: String = row.get(6)?;
                let engine_json: String = row.get(7)?;
                let extraction_frame: Vec<u8> = row.get(8)?;
                let entry_wiring_json: String = row.get(9)?;
                let digest_vec: Vec<u8> = row.get(10)?;
                let payload_digest: [u8; 16] = digest_vec
                    .try_into()
                    .map_err(|_| refusal("staged payload_digest length != 16"))?;
                let route_sites_bytes: Option<i64> = row.get(11)?;
                let symbol_count: i64 = row.get(12)?;
                let route_count: i64 = row.get(13)?;
                let clone_block_count: i64 = row.get(14)?;

                let file_id = Self::ensure_path_id_cached(tx, path_ids, &file_path)?;
                let (payload_id, payload_state) = {
                    let _charge = charge(&mut spent.payloads);
                    Self::ensure_payload_id(
                        tx,
                        StoredPayload {
                            file_id,
                            content_hash,
                            language: &language,
                            grammar_version: &grammar_version,
                            analyzer_version: &analyzer_version,
                            parse_outcome_json: &parse_outcome_json,
                            engine_json: &engine_json,
                            extraction_frame: &extraction_frame,
                            entry_wiring_json: &entry_wiring_json,
                            payload_digest: &payload_digest,
                            route_sites_bytes,
                        },
                    )?
                };

                let mut write_children = true;
                if payload_state == PayloadState::Reused {
                    let stored_nodes: i64 = tx
                        .prepare_cached("SELECT COUNT(*) FROM payload_nodes WHERE payload_id = ?1")?
                        .query_row(params![payload_id], |r| r.get(0))?;
                    let stored_routes: i64 = tx
                        .prepare_cached(
                            "SELECT COUNT(*) FROM payload_routes WHERE payload_id = ?1",
                        )?
                        .query_row(params![payload_id], |r| r.get(0))?;
                    let stored_blocks: i64 = tx
                        .prepare_cached(
                            "SELECT COUNT(*) FROM payload_clone_blocks WHERE payload_id = ?1",
                        )?
                        .query_row(params![payload_id], |r| r.get(0))?;
                    if stored_nodes == symbol_count
                        && stored_routes == route_count
                        && stored_blocks == clone_block_count
                    {
                        nodes_cursor.skip_ord(ord)?;
                        blocks_cursor.skip_ord(ord)?;
                        literals_cursor.skip_ord(ord)?;
                        routes_cursor.skip_ord(ord)?;
                        if let Some(expected_bytes) = route_sites_bytes {
                            let mut sites = Vec::new();
                            while let Some(site) = sites_cursor.next_for_ord(ord)? {
                                sites.push(site);
                            }
                            let stored_bytes: Option<i64> = tx
                                .prepare_cached(
                                    "SELECT route_sites_bytes FROM file_payloads WHERE payload_id = ?1",
                                )?
                                .query_row(params![payload_id], |r| r.get(0))?;
                            let stored_sites: i64 = tx
                                .prepare_cached(
                                    "SELECT COUNT(*) FROM payload_route_sites WHERE payload_id = ?1",
                                )?
                                .query_row(params![payload_id], |r| r.get(0))?;
                            if stored_bytes != Some(expected_bytes)
                                || usize::try_from(stored_sites).ok() != Some(sites.len())
                            {
                                tx.prepare_cached(
                                    "DELETE FROM payload_route_sites WHERE payload_id = ?1",
                                )?
                                .execute(params![payload_id])?;
                                let mut ins_site = tx.prepare_cached(
                                    "INSERT INTO payload_route_sites
                                        (payload_id, ord_in_file, line, url, verb, response_var,
                                         keys_json, unreadable_count)
                                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                                )?;
                                for (
                                    ord_in_file,
                                    line,
                                    url,
                                    verb,
                                    response_var,
                                    keys_json,
                                    unreadable_count,
                                ) in sites
                                {
                                    ins_site.execute(params![
                                        payload_id,
                                        ord_in_file,
                                        line,
                                        url,
                                        verb,
                                        response_var,
                                        keys_json,
                                        unreadable_count,
                                    ])?;
                                }
                                tx.prepare_cached(
                                    "UPDATE file_payloads SET route_sites_bytes = ?2 WHERE payload_id = ?1",
                                )?
                                .execute(params![payload_id, expected_bytes])?;
                            }
                        } else {
                            sites_cursor.skip_ord(ord)?;
                        }
                        write_children = false;
                    } else {
                        Self::delete_payload_rows(tx, payload_id)?;
                        if let Some(expected_bytes) = route_sites_bytes {
                            tx.prepare_cached(
                                "UPDATE file_payloads SET route_sites_bytes = ?2 WHERE payload_id = ?1",
                            )?
                            .execute(params![payload_id, expected_bytes])?;
                        }
                    }
                }

                if write_children {
                    fts_chunk.clear();
                    ask_fts_chunk.clear();
                    ask_body_fts_chunk.clear();
                    while let Some((
                        ord_in_file,
                        name,
                        qualified_name,
                        kind,
                        span_start,
                        span_end,
                        is_exported,
                        body_exact,
                        body_structural,
                        body_nodes,
                        body_sketch,
                        ask_name,
                        ask_qname,
                        ask_doc,
                        ask_body,
                    )) = nodes_cursor.next_for_ord(ord)?
                    {
                        let fts_rowid =
                            Self::fts_rowid(payload_id, usize::try_from(ord_in_file).unwrap_or(0))?;
                        {
                            let _charge = charge(&mut spent.nodes);
                            tx.prepare_cached(
                                "INSERT INTO payload_nodes
                                    (payload_id, ord_in_file, name, qualified_name, kind, span_start,
                                     span_end, is_exported, body_exact, body_structural, body_nodes, body_sketch)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                            )?
                            .execute(params![
                                payload_id,
                                ord_in_file,
                                name,
                                qualified_name,
                                kind,
                                span_start,
                                span_end,
                                is_exported,
                                body_exact,
                                body_structural,
                                body_nodes,
                                body_sketch,
                            ])?;
                        }
                        fts_chunk.push((fts_rowid, name, qualified_name));
                        ask_fts_chunk.push((fts_rowid, ask_name, ask_qname, ask_doc));
                        if let Some(body) = ask_body {
                            ask_body_fts_chunk.push((fts_rowid, body));
                        }
                        if fts_chunk.len() == FTS_CHUNK_SIZE {
                            let _charge = charge(&mut spent.fts);
                            let mut params_vec: Vec<&dyn ToSql> =
                                Vec::with_capacity(FTS_CHUNK_SIZE * 4);
                            for item in &fts_chunk {
                                params_vec.push(&item.0);
                                params_vec.push(&item.1);
                                params_vec.push(&item.2);
                                params_vec.push(&file_path);
                            }
                            tx.prepare_cached(FTS_50_SQL)?
                                .execute(params_from_iter(params_vec.iter()))?;
                            fts_chunk.clear();

                            let mut ask_params: Vec<&dyn ToSql> =
                                Vec::with_capacity(FTS_CHUNK_SIZE * 4);
                            for item in &ask_fts_chunk {
                                ask_params.push(&item.0);
                                ask_params.push(&item.1);
                                ask_params.push(&item.2);
                                ask_params.push(&item.3);
                            }
                            tx.prepare_cached(ASK_FTS_50_SQL)?
                                .execute(params_from_iter(ask_params.iter()))?;
                            ask_fts_chunk.clear();

                            if ask_body_fts_chunk.len() == FTS_CHUNK_SIZE {
                                let mut ask_body_params: Vec<&dyn ToSql> =
                                    Vec::with_capacity(FTS_CHUNK_SIZE * 2);
                                for item in &ask_body_fts_chunk {
                                    ask_body_params.push(&item.0);
                                    ask_body_params.push(&item.1);
                                }
                                tx.prepare_cached(ASK_BODY_FTS_50_SQL)?
                                    .execute(params_from_iter(ask_body_params.iter()))?;
                                ask_body_fts_chunk.clear();
                            }
                        }
                    }
                    if !fts_chunk.is_empty() {
                        let _charge = charge(&mut spent.fts);
                        let mut single_stmt = tx.prepare_cached(
                            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                             VALUES (?1, ?2, ?3, ?4)",
                        )?;
                        for (rowid, name, qname) in fts_chunk.drain(..) {
                            single_stmt.execute(params![rowid, name, qname, file_path])?;
                        }
                        let mut single_ask_stmt = tx.prepare_cached(
                            "INSERT INTO ask_fts (rowid, name, qualified_name, docstring)
                             VALUES (?1, ?2, ?3, ?4)",
                        )?;
                        for (rowid, name, qname, doc) in ask_fts_chunk.drain(..) {
                            single_ask_stmt.execute(params![rowid, name, qname, doc])?;
                        }
                        if !ask_body_fts_chunk.is_empty() {
                            let mut single_ask_body_stmt = tx.prepare_cached(
                                "INSERT INTO ask_body_fts (rowid, body)
                                 VALUES (?1, ?2)",
                            )?;
                            for (rowid, body) in ask_body_fts_chunk.drain(..) {
                                single_ask_body_stmt.execute(params![rowid, body])?;
                            }
                        }
                    }

                    {
                        let _charge = charge(&mut spent.nodes);
                        let mut block_stmt = tx.prepare_cached(
                            "INSERT INTO payload_clone_blocks
                                (payload_id, ord_in_file, owner_name, owner_qualified_name, block_kind,
                                 span_start, span_end, body_exact, body_structural, body_nodes, body_sketch)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                        )?;
                        while let Some((
                            ord_in_file,
                            owner_name,
                            owner_qualified_name,
                            block_kind,
                            span_start,
                            span_end,
                            body_exact,
                            body_structural,
                            body_nodes,
                            body_sketch,
                        )) = blocks_cursor.next_for_ord(ord)?
                        {
                            block_stmt.execute(params![
                                payload_id,
                                ord_in_file,
                                owner_name,
                                owner_qualified_name,
                                block_kind,
                                span_start,
                                span_end,
                                body_exact,
                                body_structural,
                                body_nodes,
                                body_sketch,
                            ])?;
                        }
                    }

                    {
                        let _charge = charge(&mut spent.literals);
                        let mut lit_stmt = tx.prepare_cached(LITERAL_INSERT_SQL)?;
                        while let Some((line, span_start, value, qualified_name, symbol_name)) =
                            literals_cursor.next_for_ord(ord)?
                        {
                            lit_stmt.execute(params![
                                payload_id,
                                line,
                                span_start,
                                value,
                                qualified_name,
                                symbol_name,
                            ])?;
                        }
                    }

                    {
                        let mut route_stmt = tx.prepare_cached(
                            "INSERT INTO payload_routes
                                (payload_id, ord_in_file, node_id, path_pattern, http_method,
                                 framework, span_start, span_end, middleware_json)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        )?;
                        while let Some((
                            ord_in_file,
                            node_id,
                            path_pattern,
                            http_method,
                            framework,
                            span_start,
                            span_end,
                            middleware_json,
                        )) = routes_cursor.next_for_ord(ord)?
                        {
                            route_stmt.execute(params![
                                payload_id,
                                ord_in_file,
                                node_id,
                                path_pattern,
                                http_method,
                                framework,
                                span_start,
                                span_end,
                                middleware_json,
                            ])?;
                        }
                    }

                    {
                        let mut site_stmt = tx.prepare_cached(
                            "INSERT INTO payload_route_sites
                                (payload_id, ord_in_file, line, url, verb, response_var,
                                 keys_json, unreadable_count)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        )?;
                        while let Some((
                            ord_in_file,
                            line,
                            url,
                            verb,
                            response_var,
                            keys_json,
                            unreadable_count,
                        )) = sites_cursor.next_for_ord(ord)?
                        {
                            site_stmt.execute(params![
                                payload_id,
                                ord_in_file,
                                line,
                                url,
                                verb,
                                response_var,
                                keys_json,
                                unreadable_count,
                            ])?;
                        }
                    }
                }

                {
                    let _charge = charge(&mut spent.file_rows);
                    member_files.insert(file_id);
                    match open_rows.get(&file_id) {
                        Some((_, open_payload)) if *open_payload == payload_id => {}
                        existing => {
                            if let Some((row_id, _)) = existing {
                                tx.prepare_cached(
                                    "UPDATE file_rows SET valid_to = ?2
                                      WHERE row_id = ?1 AND valid_to IS NULL",
                                )?
                                .execute(params![row_id, gen_id])?;
                            }
                            tx.prepare_cached(
                                "INSERT INTO file_rows (file_id, payload_id, valid_from)
                                 VALUES (?1, ?2, ?3)",
                            )?
                            .execute(params![file_id, payload_id, gen_id])?;
                        }
                    }
                }
            }
            Ok(())
        })();

        if rebuild_literals_index {
            let _charge = charge(&mut spent.literals);
            let _ = tx
                .prepare_cached(LITERAL_INSERT_SQL)
                .map(|stmt| stmt.discard());
            if loop_result.is_ok() {
                tx.execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_payload_literals_value
                        ON payload_literals (value)",
                )?;
            }
        }
        loop_result
    }


    /// Load all live resolved edges from `edge_rows WHERE valid_to IS NULL`
    /// inside an active commit transaction. Only called when
    /// `scoped_resolution_slice` is active and a secondary summary/intel
    /// carry-forward fast path could not be reused.
    #[cfg(feature = "parse")]
    fn load_live_resolved_edges_in_tx(
        tx: &rusqlite::Transaction<'_>,
        kind_labels: &std::collections::HashMap<EdgeKind, String>,
    ) -> Result<Vec<ResolvedEdge>> {
        let label_to_kind: std::collections::HashMap<&str, EdgeKind> =
            kind_labels.iter().map(|(k, v)| (v.as_str(), *k)).collect();
        let mut stmt = tx.prepare(
            "SELECT sp.path, tp.path, e.source_symbol, e.target_symbol,
                    e.edge_kind, e.confidence
               FROM edge_rows e
               JOIN paths sp ON sp.id = e.source_file_id
               JOIN paths tp ON tp.id = e.target_file_id
              WHERE e.valid_to IS NULL
              ORDER BY e.edge_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let source_file: String = row.get(0)?;
            let target_file: String = row.get(1)?;
            let source_symbol: String = row.get(2)?;
            let target_symbol: String = row.get(3)?;
            let kind_str: String = row.get(4)?;
            let confidence: f64 = row.get(5)?;
            let edge_kind =
                match label_to_kind.get(kind_str.as_str()).copied() {
                    Some(kind) => kind,
                    None => serde_json::from_str::<EdgeKind>(&format!("\"{kind_str}\"")).map_err(
                        |err| refusal(format!("invalid persisted edge_kind '{kind_str}': {err}")),
                    )?,
                };
            out.push(ResolvedEdge {
                source_file,
                target_file,
                source_symbol,
                target_symbol,
                edge_kind,
                confidence: Confidence(confidence as f32),
                resolution: None,
                evidence: None,
                details: None,
                access_mode: None,
            });
        }
        Ok(out)
    }

    /// Load all live unresolved references from `unresolved_rows WHERE valid_to IS NULL`
    /// inside an active commit transaction. Only called when
    /// `scoped_resolution_slice` is active and the summary snapshot carry-forward
    /// fast path could not be reused.
    #[cfg(feature = "parse")]
    fn load_live_unresolved_in_tx(
        tx: &rusqlite::Transaction<'_>,
    ) -> Result<Vec<UnresolvedReference>> {
        let mut stmt = tx.prepare(
            "SELECT p.path, u.source_symbol, u.callee_name, c.text, u.receiver
               FROM unresolved_rows u
               JOIN paths p ON p.id = u.source_file_id
               JOIN unresolved_texts c ON c.id = u.classification_id
              WHERE u.valid_to IS NULL
              ORDER BY u.unresolved_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        let placeholder_res = std::sync::Arc::new(Resolution::Unresolved {
            reason: String::new(),
        });
        while let Some(row) = rows.next()? {
            let source_file: String = row.get(0)?;
            let source_symbol: String = row.get(1)?;
            let callee_name: String = row.get(2)?;
            let class_str: String = row.get(3)?;
            let receiver: Option<String> = row.get(4)?;
            let class = match class_str.as_str() {
                "builtin" => UnresolvedClass::Builtin,
                "host_global" => UnresolvedClass::HostGlobal {
                    environment: String::new(),
                },
                "local_binding" => UnresolvedClass::LocalBinding,
                "external" => UnresolvedClass::External {
                    module: String::new(),
                },
                "uninferred_receiver" => UnresolvedClass::UninferredReceiver,
                "unresolved_member" => UnresolvedClass::UnresolvedMember,
                "no_namesake" => UnresolvedClass::NoNamesake,
                "module_path" => UnresolvedClass::ModulePath,
                _ => UnresolvedClass::Unresolved,
            };
            out.push(UnresolvedReference {
                source_file,
                source_symbol,
                callee_name,
                kind: UnresolvedKind::Call,
                resolution: std::sync::Arc::clone(&placeholder_res),
                class,
                receiver,
                site: None,
            });
        }
        Ok(out)
    }

    /// Count live unresolved references grouped by persisted classification
    /// label (`builtin`, `host_global`, etc.) for the latest committed
    /// generation.
    #[cfg(feature = "parse")]
    pub fn latest_unresolved_class_counts(
        &self,
    ) -> Result<std::collections::BTreeMap<String, usize>> {
        let conn = lock_conn(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT c.text, COUNT(*)
               FROM unresolved_rows u
               JOIN unresolved_texts c ON c.id = u.classification_id
              WHERE u.valid_to IS NULL
              GROUP BY c.text",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = std::collections::BTreeMap::new();
        while let Some(row) = rows.next()? {
            let label: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            out.insert(label, usize::try_from(count).unwrap_or(0));
        }
        Ok(out)
    }
}

#[cfg(feature = "parse")]
const SCOPED_IN_CHUNK_SIZE: usize = 500;

#[cfg(feature = "parse")]
const SCOPED_FULL_SCAN_MIN_CHANGED: usize = 50;

#[cfg(feature = "parse")]
const INCREMENTAL_TEXT_LOOKUP_LIMIT: usize = 20_000;

#[cfg(feature = "parse")]
fn placeholders(count: usize) -> String {
    debug_assert!(count > 0);
    let mut sql = String::with_capacity(count * 2 - 1);
    for idx in 0..count {
        if idx > 0 {
            sql.push(',');
        }
        sql.push('?');
    }
    sql
}

#[cfg(feature = "parse")]
fn select_changed_live_files(
    stored_digests: &std::collections::HashMap<u32, RowSetDigest>,
    unchanged_files: &std::collections::HashSet<u32>,
) -> (Vec<u32>, usize) {
    let mut changed = Vec::new();
    let mut total_live = 0usize;
    for (&file_id, digest) in stored_digests {
        if digest.rows == 0 {
            continue;
        }
        total_live += 1;
        if !unchanged_files.contains(&file_id) {
            changed.push(file_id);
        }
    }
    changed.sort_unstable();
    (changed, total_live)
}

#[cfg(feature = "parse")]
fn should_use_full_scan(changed_len: usize, total_stored_live_files: usize) -> bool {
    changed_len > SCOPED_FULL_SCAN_MIN_CHANGED && changed_len * 2 > total_stored_live_files
}

#[cfg(feature = "parse")]
const UNRESOLVED_INSERT_SQL: &str = "INSERT INTO unresolved_rows
                 (source_file_id, source_symbol, callee_name, reason_id, classification_id,
                  receiver, valid_from, valid_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)";

#[cfg(feature = "parse")]
fn unresolved_tuple_at<'a, R: ResolutionView>(
    index: usize,
    source_ids: &[u32],
    reason_ids: &[i64],
    class_ids: &[i64],
    resolution: &'a R,
) -> UnresolvedTuple<'a> {
    let unresolved = resolution.unresolved_at(index);
    debug_assert_ne!(reason_ids[index], i64::MIN);
    debug_assert_ne!(class_ids[index], i64::MIN);
    UnresolvedTuple {
        source_file_id: source_ids[index],
        source_symbol: std::borrow::Cow::Borrowed(unresolved.source_symbol),
        callee_name: std::borrow::Cow::Borrowed(unresolved.callee_name),
        reason_id: reason_ids[index],
        classification_id: class_ids[index],
        receiver: unresolved.receiver.map(std::borrow::Cow::Borrowed),
    }
}

#[cfg(feature = "parse")]
#[derive(Hash)]
enum UnresolvedReasonDigest<'a> {
    Unresolved(&'a str),
    Other(&'a str),
}

#[cfg(feature = "parse")]
#[derive(Hash)]
struct UnresolvedDigestTuple<'a> {
    source_file_id: u32,
    source_symbol: &'a str,
    callee_name: &'a str,
    reason: UnresolvedReasonDigest<'a>,
    classification: &'a str,
    receiver: Option<&'a str>,
}

#[cfg(feature = "parse")]
fn absorb_unresolved_digest(
    digests: &mut std::collections::HashMap<u32, RowSetDigest>,
    source_file_id: u32,
    unresolved: UnresolvedRef<'_>,
    scratch: &mut String,
) {
    use std::fmt::Write as _;
    let reason = match unresolved.resolution {
        devmap_resolve::model::Resolution::Unresolved { reason } => {
            UnresolvedReasonDigest::Unresolved(reason.as_str())
        }
        other => {
            scratch.clear();
            let _ = write!(scratch, "{other:?}");
            UnresolvedReasonDigest::Other(scratch.as_str())
        }
    };
    let tuple = UnresolvedDigestTuple {
        source_file_id,
        source_symbol: unresolved.source_symbol,
        callee_name: unresolved.callee_name,
        reason,
        classification: unresolved.class.label(),
        receiver: unresolved.receiver,
    };
    digests.entry(source_file_id).or_default().absorb(&tuple);
}

#[cfg(feature = "parse")]
fn fold_unresolved_digests<R: ResolutionView>(
    source_ids: &[u32],
    resolution: &R,
) -> std::collections::HashMap<u32, RowSetDigest> {
    let mut digests: std::collections::HashMap<u32, RowSetDigest> =
        std::collections::HashMap::new();
    let mut scratch = String::new();
    for (index, unresolved) in resolution.unresolved_iter().enumerate() {
        absorb_unresolved_digest(&mut digests, source_ids[index], unresolved, &mut scratch);
    }
    digests
}

#[cfg(feature = "parse")]
struct FreshComparison {
    summary_inputs_unchanged: bool,
    symbol_sizes_unchanged: bool,
    arch_inputs_unchanged: bool,
    dead_inputs_unchanged: bool,
}

#[cfg(feature = "parse")]
impl FreshComparison {
    fn all_changed() -> Self {
        Self {
            summary_inputs_unchanged: false,
            symbol_sizes_unchanged: false,
            arch_inputs_unchanged: false,
            dead_inputs_unchanged: false,
        }
    }
}

#[cfg(feature = "parse")]
fn compare_fresh_against_prev(
    tx: &rusqlite::Transaction<'_>,
    fresh: &[&Extraction],
    open_rows: &std::collections::HashMap<u32, (i64, i64)>,
    path_ids: &std::collections::HashMap<String, u32>,
) -> Result<FreshComparison> {
    let mut summary_inputs_unchanged = true;
    let mut symbol_sizes_unchanged = true;
    let mut arch_inputs_unchanged = true;
    let mut dead_inputs_unchanged = true;

    let mut cur_payload_stmt = tx.prepare_cached(
        "SELECT payload_id FROM file_rows WHERE file_id = ?1 AND valid_to IS NULL",
    )?;
    let mut meta_stmt = tx.prepare_cached(
        "SELECT language, engine_json, parse_outcome_json, entry_wiring_json
           FROM file_payloads WHERE payload_id = ?1",
    )?;
    let mut nodes_stmt = tx.prepare_cached(
        "SELECT name, qualified_name, kind, span_start, span_end, is_exported, body_nodes
           FROM payload_nodes WHERE payload_id = ?1",
    )?;

    for ext in fresh {
        let Some(&file_id) = path_ids.get(&ext.file_path) else {
            return Ok(FreshComparison::all_changed());
        };
        let Some(&(_, old_pid)) = open_rows.get(&file_id) else {
            return Ok(FreshComparison::all_changed());
        };
        let new_pid: Option<i64> = cur_payload_stmt
            .query_row(params![file_id], |row| row.get(0))
            .optional()?;
        if new_pid == Some(old_pid) {
            continue;
        }
        let Some((old_lang, old_engine_json, old_outcome_json, old_wiring_json)) = meta_stmt
            .query_row(params![old_pid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .optional()?
        else {
            return Ok(FreshComparison::all_changed());
        };
        let old_engine: devmap_extract::model::ExtractionEngine =
            match serde_json::from_str(&old_engine_json) {
                Ok(v) => v,
                Err(_) => return Ok(FreshComparison::all_changed()),
            };
        let old_outcome: devmap_extract::model::ParseOutcome =
            match serde_json::from_str(&old_outcome_json) {
                Ok(v) => v,
                Err(_) => return Ok(FreshComparison::all_changed()),
            };
        let old_display_lang = if old_lang == "c" {
            devmap_extract::model::code_language_of(&old_lang, &old_engine).to_string()
        } else {
            old_lang.clone()
        };
        let new_display_lang = if ext.language == "c" {
            devmap_extract::model::code_language_of(&ext.language, &ext.engine).to_string()
        } else {
            ext.language.clone()
        };
        let old_clean = matches!(old_outcome, devmap_extract::model::ParseOutcome::Clean);
        let new_clean = matches!(
            ext.parse_outcome,
            devmap_extract::model::ParseOutcome::Clean
        );
        let old_blind = devmap_extract::model::is_call_blind(&old_lang, &old_engine, &old_outcome);
        let new_blind =
            devmap_extract::model::is_call_blind(&ext.language, &ext.engine, &ext.parse_outcome);
        if old_lang != ext.language
            || old_display_lang != new_display_lang
            || old_clean != new_clean
            || old_blind != new_blind
        {
            summary_inputs_unchanged = false;
        }

        let new_wiring_json = entry_wiring_json(&ext.wiring).ok();
        let wiring_matches = old_wiring_json.is_some() && old_wiring_json == new_wiring_json;
        if !wiring_matches {
            arch_inputs_unchanged = false;
            dead_inputs_unchanged = false;
        }

        type NodeTuple = (String, String, String, i64, i64, i64, Option<i64>);
        let mut old_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut old_sizes: Vec<NodeTuple> = Vec::new();
        let mut old_total_nodes = 0usize;
        {
            let mut rows = nodes_stmt.query(params![old_pid])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                let qn: String = row.get(1)?;
                let kind: String = row.get(2)?;
                let start: i64 = row.get(3)?;
                let end: i64 = row.get(4)?;
                let is_exported: i64 = row.get(5)?;
                let body_nodes: Option<i64> = row.get(6)?;
                old_total_nodes += 1;
                old_names.insert(name.clone());
                if kind != "File" {
                    old_sizes.push((name, qn, kind, start, end, is_exported, body_nodes));
                }
            }
        }
        old_sizes.sort();

        let mut new_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut new_sizes: Vec<NodeTuple> = Vec::new();
        for sym in &ext.symbols {
            new_names.insert(sym.name.clone());
            if sym.kind != devmap_extract::model::SymbolKind::File {
                new_sizes.push((
                    sym.name.clone(),
                    sym.qualified_name.clone(),
                    format!("{:?}", sym.kind),
                    sym.span.start_byte as i64,
                    sym.span.end_byte as i64,
                    i64::from(sym.is_exported),
                    sym.body_signature.map(|s| i64::from(s.nodes)),
                ));
            }
        }
        new_sizes.sort();

        if old_names != new_names {
            summary_inputs_unchanged = false;
        }
        if old_total_nodes != ext.symbols.len() {
            arch_inputs_unchanged = false;
        }
        if old_sizes != new_sizes {
            symbol_sizes_unchanged = false;
            dead_inputs_unchanged = false;
        }
    }

    Ok(FreshComparison {
        summary_inputs_unchanged,
        symbol_sizes_unchanged,
        arch_inputs_unchanged,
        dead_inputs_unchanged,
    })
}

#[cfg(feature = "parse")]
fn coverage_gaps_match_prev(
    tx: &rusqlite::Transaction<'_>,
    prev_gen: u32,
    gap_rows: &[(String, String, String)],
) -> Result<bool> {
    let mut prev_rows: Vec<(String, String, String)> = Vec::new();
    let mut stmt = tx.prepare_cached(
        "SELECT gap, path, reason FROM generation_coverage_gaps WHERE generation_id = ?1",
    )?;
    let mut rows = stmt.query(params![prev_gen])?;
    while let Some(row) = rows.next()? {
        prev_rows.push((row.get(0)?, row.get(1)?, row.get(2)?));
    }
    prev_rows.sort();
    let mut cur_rows = gap_rows.to_vec();
    cur_rows.sort();
    cur_rows.dedup();
    Ok(prev_rows == cur_rows)
}

#[cfg(feature = "parse")]
fn packages_match_prev(
    tx: &rusqlite::Transaction<'_>,
    prev_gen: u32,
    manifests: Option<&devmap_extract::PackageManifestSet>,
) -> Result<bool> {
    let mut prev_pkgs: Vec<(String, String, String, String, String, i32)> = Vec::new();
    {
        let mut stmt = tx.prepare_cached(
            "SELECT package_id, name, ecosystem, root_dir, manifest_path, is_root
               FROM generation_packages WHERE generation_id = ?1 ORDER BY package_id",
        )?;
        let mut rows = stmt.query(params![prev_gen])?;
        while let Some(row) = rows.next()? {
            prev_pkgs.push((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ));
        }
    }
    let Some(manifests) = manifests else {
        return Ok(prev_pkgs.is_empty());
    };
    let mut cur_pkgs: Vec<(String, String, String, String, String, i32)> = manifests
        .packages
        .iter()
        .map(|p| {
            (
                p.package_id.clone(),
                p.name.clone(),
                p.ecosystem.clone(),
                p.root_dir.clone(),
                p.manifest_path.clone(),
                i32::from(p.is_root),
            )
        })
        .collect();
    cur_pkgs.sort();
    if prev_pkgs != cur_pkgs {
        return Ok(false);
    }
    let mut prev_members: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = tx.prepare_cached(
            "SELECT package_id, member_prefix
               FROM generation_package_members WHERE generation_id = ?1
              ORDER BY package_id, member_prefix",
        )?;
        let mut rows = stmt.query(params![prev_gen])?;
        while let Some(row) = rows.next()? {
            prev_members.push((row.get(0)?, row.get(1)?));
        }
    }
    let mut cur_members: Vec<(String, String)> = Vec::new();
    for pkg in &manifests.packages {
        for prefix in &pkg.member_prefixes {
            cur_members.push((pkg.package_id.clone(), prefix.clone()));
        }
    }
    cur_members.sort();
    if prev_members != cur_members {
        return Ok(false);
    }
    let mut prev_deps: Vec<(String, String, Option<String>, String)> = Vec::new();
    {
        let mut stmt = tx.prepare_cached(
            "SELECT package_id, target_name, target_package_id, dep_kind
               FROM generation_package_deps WHERE generation_id = ?1
              ORDER BY package_id, target_name, target_package_id, dep_kind",
        )?;
        let mut rows = stmt.query(params![prev_gen])?;
        while let Some(row) = rows.next()? {
            prev_deps.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
        }
    }
    let mut cur_deps: Vec<(String, String, Option<String>, String)> = Vec::new();
    for pkg in &manifests.packages {
        for dep in &pkg.dependencies {
            cur_deps.push((
                pkg.package_id.clone(),
                dep.target_name.clone(),
                dep.target_package_id.clone(),
                dep.kind.clone(),
            ));
        }
    }
    cur_deps.sort();
    Ok(prev_deps == cur_deps)
}

#[cfg(feature = "parse")]
fn dead_symbols_match_prev_for_files(
    tx: &rusqlite::Transaction<'_>,
    prev_gen: u32,
    dead_symbols: &[devmap_analyze::model::DeadSymbolReport],
    fresh_paths: &std::collections::HashSet<&str>,
) -> Result<bool> {
    type DeadRow = (
        u32,
        String,
        String,
        i64,
        i32,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<i64>,
    );
    let mut stmt = tx.prepare_cached(
        "SELECT ordinal, file_path, symbol_name, confidence, is_exempt,
                exemption_reason, evidence_sites, evidence_path, evidence_byte,
                test_reachability, test_caller_count
           FROM generation_dead_symbols
          WHERE generation_id = ?1 AND file_path = ?2
          ORDER BY ordinal",
    )?;
    for &path in fresh_paths {
        let mut prev_rows: Vec<DeadRow> = Vec::new();
        let mut rows = stmt.query(params![prev_gen, path])?;
        while let Some(row) = rows.next()? {
            let conf: f64 = row.get(3)?;
            prev_rows.push((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                (conf * 1000.0).round() as i64,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
                row.get(10)?,
            ));
        }
        let cur_rows: Vec<DeadRow> = dead_symbols
            .iter()
            .enumerate()
            .filter(|(_, d)| d.file_path == path)
            .map(|(ordinal, dead)| {
                let evidence = dead.evidence.as_ref();
                (
                    ordinal as u32,
                    dead.file_path.clone(),
                    dead.symbol_name.clone(),
                    confidence_millis(dead.confidence),
                    dead.is_exempt as i32,
                    dead.exemption_reason.clone(),
                    evidence.map(|e| e.sites as i64),
                    evidence.and_then(|e| e.first_path.clone()),
                    evidence.and_then(|e| e.first_byte.map(|b| b as i64)),
                    dead.test_reachability.map(|r| r.as_str().to_string()),
                    dead.test_caller_count.map(|c| c as i64),
                )
            })
            .collect();
        if prev_rows != cur_rows {
            return Ok(false);
        }
    }
    Ok(true)
}

/// One SQLite statement bound without rusqlite's per-row `ToSql` copy.
///
/// `SQLITE_STATIC` is safe only while every bound pointer stays valid until
/// `sqlite3_step` returns. Callers pass strings owned by the resolution or by
/// the intern table for this write, never a temporary.
#[cfg(feature = "parse")]
struct BoundStmt {
    db: *mut rusqlite::ffi::sqlite3,
    stmt: *mut rusqlite::ffi::sqlite3_stmt,
}

#[cfg(feature = "parse")]
impl Drop for BoundStmt {
    fn drop(&mut self) {
        unsafe { rusqlite::ffi::sqlite3_finalize(self.stmt) };
    }
}

#[cfg(feature = "parse")]
fn sqlite_call_error(
    db: *mut rusqlite::ffi::sqlite3,
    rc: i32,
    what: &'static str,
) -> rusqlite::Error {
    let detail = unsafe {
        let ptr = rusqlite::ffi::sqlite3_errmsg(db);
        if ptr.is_null() {
            None
        } else {
            Some(std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned())
        }
    };
    let message = match detail {
        Some(text) if !text.is_empty() => format!("{what}: {text}"),
        _ => what.to_string(),
    };
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rc), Some(message))
}

#[cfg(feature = "parse")]
impl BoundStmt {
    fn prepare(tx: &rusqlite::Transaction<'_>, sql: &str) -> Result<Self> {
        // Safety: this thread is the only one using the connection. The
        // digest worker hashes row identities and does not touch SQLite.
        // The handle is not closed here; `Drop` finalizes only the statement.
        let db = unsafe { tx.handle() };
        let sql = std::ffi::CString::new(sql)
            .map_err(|_| refusal("a ledger statement contains an embedded nul"))?;
        let mut stmt = std::ptr::null_mut();
        let rc = unsafe {
            rusqlite::ffi::sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
        };
        if rc != rusqlite::ffi::SQLITE_OK {
            return Err(sqlite_call_error(db, rc, "prepare ledger statement"));
        }
        Ok(Self { db, stmt })
    }

    fn fail(&self, rc: i32, what: &'static str) -> rusqlite::Error {
        sqlite_call_error(self.db, rc, what)
    }

    fn bind_i64(&self, index: i32, value: i64) -> Result<()> {
        let rc = unsafe { rusqlite::ffi::sqlite3_bind_int64(self.stmt, index, value) };
        if rc != rusqlite::ffi::SQLITE_OK {
            return Err(self.fail(rc, "bind ledger integer"));
        }
        Ok(())
    }

    fn bind_null(&self, index: i32) -> Result<()> {
        let rc = unsafe { rusqlite::ffi::sqlite3_bind_null(self.stmt, index) };
        if rc != rusqlite::ffi::SQLITE_OK {
            return Err(self.fail(rc, "bind ledger null"));
        }
        Ok(())
    }

    fn bind_text(&self, index: i32, text: &str) -> Result<()> {
        let rc = unsafe {
            let (ptr, len) = if text.is_empty() {
                (c"".as_ptr(), 0)
            } else {
                (
                    text.as_ptr().cast::<std::os::raw::c_char>(),
                    text.len() as rusqlite::ffi::sqlite3_uint64,
                )
            };
            rusqlite::ffi::sqlite3_bind_text64(
                self.stmt,
                index,
                ptr,
                len,
                rusqlite::ffi::SQLITE_STATIC(),
                rusqlite::ffi::SQLITE_UTF8 as std::os::raw::c_uchar,
            )
        };
        if rc != rusqlite::ffi::SQLITE_OK {
            return Err(self.fail(rc, "bind ledger text"));
        }
        Ok(())
    }

    fn step_done(&self) -> Result<()> {
        let stepped = unsafe { rusqlite::ffi::sqlite3_step(self.stmt) };
        let reset = unsafe { rusqlite::ffi::sqlite3_reset(self.stmt) };
        if stepped != rusqlite::ffi::SQLITE_DONE {
            return Err(self.fail(stepped, "step ledger insert"));
        }
        if reset != rusqlite::ffi::SQLITE_OK {
            return Err(self.fail(reset, "reset ledger insert"));
        }
        Ok(())
    }

    fn last_insert_rowid(&self) -> i64 {
        unsafe { rusqlite::ffi::sqlite3_last_insert_rowid(self.db) }
    }
}

#[cfg(feature = "parse")]
fn insert_fresh_texts(
    tx: &rusqlite::Transaction<'_>,
    slot_text: &[std::rc::Rc<str>],
    fresh: &[u32],
    slot_ids: &mut [i64],
) -> Result<()> {
    if fresh.is_empty() {
        return Ok(());
    }
    let stmt = BoundStmt::prepare(tx, "INSERT INTO unresolved_texts (text) VALUES (?1)")?;
    for slot in fresh {
        stmt.bind_text(1, slot_text[*slot as usize].as_ref())?;
        stmt.step_done()?;
        slot_ids[*slot as usize] = stmt.last_insert_rowid();
    }
    Ok(())
}

#[cfg(feature = "parse")]
fn write_unresolved_rows<R: ResolutionView>(
    tx: &rusqlite::Transaction<'_>,
    ledger_matched: &[bool],
    source_ids: &[u32],
    reason_ids: &[i64],
    class_ids: &[i64],
    resolution: &R,
    gen_id: u32,
) -> Result<()> {
    let stmt = BoundStmt::prepare(tx, UNRESOLVED_INSERT_SQL)?;
    let valid_from = i64::from(gen_id);
    for (index, still_valid) in ledger_matched.iter().enumerate() {
        if *still_valid {
            continue;
        }
        let tuple = unresolved_tuple_at(index, source_ids, reason_ids, class_ids, resolution);
        stmt.bind_i64(1, i64::from(tuple.source_file_id))?;
        stmt.bind_text(2, tuple.source_symbol.as_ref())?;
        stmt.bind_text(3, tuple.callee_name.as_ref())?;
        stmt.bind_i64(4, tuple.reason_id)?;
        stmt.bind_i64(5, tuple.classification_id)?;
        match tuple.receiver.as_deref() {
            Some(receiver) => stmt.bind_text(6, receiver)?,
            None => stmt.bind_null(6)?,
        }
        stmt.bind_i64(7, valid_from)?;
        stmt.step_done()?;
    }
    Ok(())
}
