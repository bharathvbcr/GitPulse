//! Bounded-batch SQLite staging for Stage 1 extraction payloads.
//!
//! During a cold or full build, holding all full `Extraction` structs in RAM
//! across Stage 1 (extraction), Stage 2 (resolution), Stage 3 (analysis), and
//! Stage 4 (SQLite persistence) costs multiple GiB on large repositories.
//!
//! `PayloadStagingDb` writes each bounded batch of extractions to an unindexed
//! temporary SQLite database in `<db_dir>/.devmap-stage-<pid>-<nonce>.sqlite`
//! immediately after extraction:
//! - Stage 1 serializes `file_payloads` zstd frames, pre-tokenizes `ask_fts` /
//!   `ask_body_fts`, scans `route_sites`, and appends flat unindexed staging
//!   rows in monotonically increasing `ord` order, then drops the full
//!   `Extraction` structs.
//! - Stage 2 reads `extraction_frame` ranges back in bounded chunks (e.g., 128
//!   files at a time) via primary-key range scans and decompresses them in
//!   parallel with Rayon.
//! - Stage 4 streams the staged rows sequentially into the target generation
//!   transaction in `devmap.sqlite` without re-decompressing or re-tokenizing.
//! - Dropping `PayloadStagingDb` (whether on success, error, or panic) closes
//!   the connection and removes the temporary SQLite file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use devmap_analyze::clones::CloneCoverage;
use devmap_extract::model::{Extraction, SymbolKind, SHINGLE_SKETCH_LEN};
use rayon::prelude::*;
use rusqlite::{params, Connection, Result};

use crate::ask_fts::{extract_symbol_body_tokens, tokenize_for_fts, MAX_ASK_FTS_DOCSTRING_TOKENS};
use crate::db::{payload_digest, refusal, serialize_route_middleware};
use crate::payload_codec::{compress_document, entry_wiring_json, inflate_json_frame};

static STAGE_NONCE: AtomicU64 = AtomicU64::new(0);

/// One staged file's precomputed rows ready for a single transaction append
/// into `PayloadStagingDb`.
struct PreparedStagedFile {
    ord: i64,
    file_path: String,
    content_hash: i64,
    language: String,
    grammar_version: String,
    analyzer_version: String,
    parse_outcome_json: String,
    engine_json: String,
    extraction_frame: Vec<u8>,
    entry_wiring_json: String,
    payload_digest: [u8; 16],
    route_sites_bytes: Option<i64>,
    symbol_count: i64,
    route_count: i64,
    clone_block_count: i64,
    is_secret_file: bool,
    nodes: Vec<PreparedNode>,
    clone_blocks: Vec<PreparedCloneBlock>,
    literals: Vec<PreparedLiteral>,
    routes: Vec<PreparedRoute>,
    route_sites: Vec<PreparedRouteSite>,
    signed_symbols: usize,
    unsigned_symbols: usize,
}

struct PreparedNode {
    ord_in_file: i64,
    name: String,
    qualified_name: String,
    kind: &'static str,
    span_start: i64,
    span_end: i64,
    is_exported: i32,
    body_exact: Option<i64>,
    body_structural: Option<i64>,
    body_nodes: Option<i64>,
    body_sketch: Option<Vec<u8>>,
    ask_name: String,
    ask_qname: String,
    ask_doc: String,
    ask_body: Option<String>,
}

struct PreparedCloneBlock {
    ord_in_file: i64,
    owner_name: String,
    owner_qualified_name: String,
    block_kind: String,
    span_start: i64,
    span_end: i64,
    body_exact: i64,
    body_structural: i64,
    body_nodes: i64,
    body_sketch: Option<Vec<u8>>,
}

struct PreparedLiteral {
    line: i64,
    span_start: i64,
    value: String,
    qualified_name: String,
    symbol_name: String,
}

struct PreparedRoute {
    ord_in_file: i64,
    node_id: String,
    path_pattern: String,
    http_method: String,
    framework: String,
    span_start: i64,
    span_end: i64,
    middleware_json: Option<String>,
}

struct PreparedRouteSite {
    ord_in_file: i64,
    line: i64,
    url: String,
    verb: String,
    response_var: String,
    keys_json: String,
    unreadable_count: i64,
}

fn encode_sketch(sketch: Option<[u32; SHINGLE_SKETCH_LEN]>) -> Option<Vec<u8>> {
    sketch.map(|vals| {
        let mut buf = Vec::with_capacity(vals.len() * 4);
        for v in vals {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf
    })
}

fn prepare_staged_file(ord: usize, extraction: &Extraction) -> Result<PreparedStagedFile> {
    let parse_outcome_json = serde_json::to_string(&extraction.parse_outcome).map_err(|error| {
        refusal(format!(
            "parse outcome serialization failed for {}: {error}",
            extraction.file_path
        ))
    })?;
    let engine_json = serde_json::to_string(&extraction.engine).map_err(|error| {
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
    let entry_wiring_json = entry_wiring_json(&durable_extraction.wiring)?;
    let digest = payload_digest(&parse_outcome_json, &engine_json, &extraction_json);
    let extraction_frame = compress_document(&extraction_json)?;
    drop(extraction_json);
    drop(durable_extraction);

    let scanned_route_sites = extraction
        .source_code
        .as_deref()
        .map(|text| devmap_extract::route_sites::scan_file(&extraction.file_path, text));
    let route_sites_bytes = scanned_route_sites
        .as_ref()
        .map(|s| i64::try_from(s.source_bytes).unwrap_or(i64::MAX));

    let identity = devmap_extract::cache::CacheKey::for_extraction(extraction);
    let source_code = extraction.source_code.as_deref();
    let is_secret_file = devmap_extract::secret::is_secret_path(&extraction.file_path);
    let has_non_file_symbols = extraction
        .symbols
        .iter()
        .any(|s| s.kind != SymbolKind::File);

    let mut signed_symbols = 0usize;
    let mut unsigned_symbols = 0usize;
    let mut nodes = Vec::with_capacity(extraction.symbols.len());
    for (ord_in_file, sym) in extraction.symbols.iter().enumerate() {
        if sym.body_signature.is_some() {
            signed_symbols += 1;
        } else {
            unsigned_symbols += 1;
        }
        let span_start = i64::try_from(sym.span.start_byte)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let span_end = i64::try_from(sym.span.end_byte)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let ask_name = tokenize_for_fts(&sym.name, None);
        let ask_qname = tokenize_for_fts(&sym.qualified_name, None);
        let ask_doc = sym
            .docstring
            .as_deref()
            .map(|doc| tokenize_for_fts(doc, Some(MAX_ASK_FTS_DOCSTRING_TOKENS)))
            .unwrap_or_default();
        let ask_body = if is_secret_file {
            None
        } else if sym.kind == SymbolKind::File && has_non_file_symbols {
            Some(String::new())
        } else {
            Some(
                source_code
                    .map(|src| {
                        extract_symbol_body_tokens(src, sym.span.start_byte, sym.span.end_byte)
                    })
                    .unwrap_or_default(),
            )
        };
        nodes.push(PreparedNode {
            ord_in_file: ord_in_file as i64,
            name: sym.name.clone(),
            qualified_name: sym.qualified_name.clone(),
            kind: sym.kind.as_str(),
            span_start,
            span_end,
            is_exported: sym.is_exported as i32,
            body_exact: sym.body_signature.map(|s| s.exact as i64),
            body_structural: sym.body_signature.map(|s| s.structural as i64),
            body_nodes: sym.body_signature.map(|s| i64::from(s.nodes)),
            body_sketch: encode_sketch(sym.body_signature.and_then(|s| s.sketch)),
            ask_name,
            ask_qname,
            ask_doc,
            ask_body,
        });
    }

    let mut clone_blocks = Vec::with_capacity(extraction.clone_blocks.len());
    for (ord_in_file, block) in extraction.clone_blocks.iter().enumerate() {
        let span_start = i64::try_from(block.span.start_byte)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let span_end = i64::try_from(block.span.end_byte)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        clone_blocks.push(PreparedCloneBlock {
            ord_in_file: ord_in_file as i64,
            owner_name: block.owner_name.clone(),
            owner_qualified_name: block.owner_qualified_name.clone(),
            block_kind: block.block_kind.clone(),
            span_start,
            span_end,
            body_exact: block.exact as i64,
            body_structural: block.structural as i64,
            body_nodes: i64::from(block.nodes),
            body_sketch: encode_sketch(block.sketch),
        });
    }

    let mut literals = Vec::new();
    for lit in &extraction.literals {
        if lit.value.is_empty() || lit.value.as_bytes().contains(&0) {
            continue;
        }
        literals.push(PreparedLiteral {
            line: i64::from(lit.line),
            span_start: i64::try_from(lit.start_byte).unwrap_or(i64::MAX),
            value: if is_secret_file {
                devmap_extract::secret::WITHHELD_LITERAL_VALUE.to_string()
            } else {
                lit.value.clone()
            },
            qualified_name: lit.enclosing_qualified_name.clone(),
            symbol_name: lit.enclosing_name.clone(),
        });
    }

    let mut routes = Vec::with_capacity(extraction.routes.len());
    for (ord_in_file, route) in extraction.routes.iter().enumerate() {
        let node_id = route.node_id(&extraction.file_path);
        let middleware_json = serialize_route_middleware(route.middleware.as_deref())?;
        let span_start = i64::try_from(route.span.start_byte)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let span_end = i64::try_from(route.span.end_byte)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        routes.push(PreparedRoute {
            ord_in_file: ord_in_file as i64,
            node_id,
            path_pattern: route.path_pattern.clone(),
            http_method: route.http_method.clone(),
            framework: route.framework.clone(),
            span_start,
            span_end,
            middleware_json,
        });
    }

    let mut route_sites = Vec::new();
    if let Some(scanned) = scanned_route_sites {
        route_sites.reserve(scanned.rows.len());
        for (ord_in_file, site) in scanned.rows.into_iter().enumerate() {
            let keys_json = serde_json::to_string(&site.accessed_keys)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
            route_sites.push(PreparedRouteSite {
                ord_in_file: ord_in_file as i64,
                line: i64::try_from(site.line).unwrap_or(i64::MAX),
                url: site.url,
                verb: site.verb,
                response_var: site.response_var,
                keys_json,
                unreadable_count: i64::try_from(site.unreadable_count).unwrap_or(i64::MAX),
            });
        }
    }

    Ok(PreparedStagedFile {
        ord: ord as i64,
        file_path: extraction.file_path.clone(),
        content_hash: extraction.content_hash as i64,
        language: extraction.language.clone(),
        grammar_version: identity.grammar_version,
        analyzer_version: identity.analyzer_version,
        parse_outcome_json,
        engine_json,
        extraction_frame,
        entry_wiring_json,
        payload_digest: digest,
        route_sites_bytes,
        symbol_count: extraction.symbols.len() as i64,
        route_count: extraction.routes.len() as i64,
        clone_block_count: extraction.clone_blocks.len() as i64,
        is_secret_file,
        nodes,
        clone_blocks,
        literals,
        routes,
        route_sites,
        signed_symbols,
        unsigned_symbols,
    })
}

/// The rows of one batch of files, ready to append. Preparing them needs no
/// connection, so a build prepares a batch while a writer thread appends the
/// one before it.
pub struct PreparedStagedBatch {
    base_ord: usize,
    files: Vec<PreparedStagedFile>,
}

impl PreparedStagedBatch {
    /// Encodes `extractions` in parallel, the first of them as file `base_ord`.
    pub fn prepare(base_ord: usize, extractions: &[Extraction]) -> Result<Self> {
        let files: Result<Vec<PreparedStagedFile>> = devmap_extract::par_map_largest_first(
            extractions,
            |ext| ext.source_code.as_ref().map_or(0, String::len),
            |offset, ext| prepare_staged_file(base_ord + offset, ext),
        )
        .into_iter()
        .collect();
        Ok(Self {
            base_ord,
            files: files?,
        })
    }
}

/// Hands prepared batches to the thread that appends them.
pub struct StagedBatchSender(std::sync::mpsc::SyncSender<PreparedStagedBatch>);

impl StagedBatchSender {
    /// `false` when the writer has stopped on an error, which
    /// [`PayloadStagingDb::append_while`] returns.
    #[must_use]
    pub fn send(&self, batch: PreparedStagedBatch) -> bool {
        self.0.send(batch).is_ok()
    }
}

/// Temporary unindexed SQLite staging database for a single build.
///
/// Automatically deletes its backing file on [`Drop`], including on error or
/// panic unwind.
pub struct PayloadStagingDb {
    path: PathBuf,
    conn: Option<Connection>,
    next_ord: usize,
    clone_coverage: CloneCoverage,
}

impl PayloadStagingDb {
    /// Creates a fresh temporary staging database in `dir`.
    pub fn create_in_dir(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(|error| {
            refusal(format!(
                "could not create staging directory {}: {error}",
                dir.display()
            ))
        })?;
        let pid = std::process::id();
        let nonce = STAGE_NONCE.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        // A build that was killed left its own behind, hundreds of megabytes of
        // it on a large tree.
        crate::db::sweep_orphaned_build_temps(dir);
        let path = dir.join(format!(
            "{}{pid}-{nonce}-{nanos}.sqlite",
            crate::db::STAGING_DB_PREFIX
        ));
        let conn = Connection::open(&path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             PRAGMA temp_store = MEMORY;
             PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA cache_size = -16000;
             CREATE TABLE staged_payloads (
                 ord INTEGER PRIMARY KEY,
                 file_path TEXT NOT NULL,
                 content_hash INTEGER NOT NULL,
                 language TEXT NOT NULL,
                 grammar_version TEXT NOT NULL,
                 analyzer_version TEXT NOT NULL,
                 parse_outcome_json TEXT NOT NULL,
                 engine_json TEXT NOT NULL,
                 extraction_frame BLOB NOT NULL,
                 entry_wiring_json TEXT NOT NULL,
                 payload_digest BLOB NOT NULL,
                 route_sites_bytes INTEGER,
                 symbol_count INTEGER NOT NULL,
                 route_count INTEGER NOT NULL,
                 clone_block_count INTEGER NOT NULL,
                 is_secret_file INTEGER NOT NULL
             );
             CREATE TABLE staged_nodes (
                 ord INTEGER NOT NULL,
                 ord_in_file INTEGER NOT NULL,
                 name TEXT NOT NULL,
                 qualified_name TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 span_start INTEGER NOT NULL,
                 span_end INTEGER NOT NULL,
                 is_exported INTEGER NOT NULL,
                 body_exact INTEGER,
                 body_structural INTEGER,
                 body_nodes INTEGER,
                 body_sketch BLOB,
                 ask_name TEXT NOT NULL,
                 ask_qname TEXT NOT NULL,
                 ask_doc TEXT NOT NULL,
                 ask_body TEXT
             );
             CREATE TABLE staged_clone_blocks (
                 ord INTEGER NOT NULL,
                 ord_in_file INTEGER NOT NULL,
                 owner_name TEXT NOT NULL,
                 owner_qualified_name TEXT NOT NULL,
                 block_kind TEXT NOT NULL,
                 span_start INTEGER NOT NULL,
                 span_end INTEGER NOT NULL,
                 body_exact INTEGER NOT NULL,
                 body_structural INTEGER NOT NULL,
                 body_nodes INTEGER NOT NULL,
                 body_sketch BLOB
             );
             CREATE TABLE staged_literals (
                 ord INTEGER NOT NULL,
                 line INTEGER NOT NULL,
                 span_start INTEGER NOT NULL,
                 value TEXT NOT NULL,
                 qualified_name TEXT,
                 symbol_name TEXT
             );
             CREATE TABLE staged_routes (
                 ord INTEGER NOT NULL,
                 ord_in_file INTEGER NOT NULL,
                 node_id TEXT NOT NULL,
                 path_pattern TEXT NOT NULL,
                 http_method TEXT NOT NULL,
                 framework TEXT NOT NULL,
                 span_start INTEGER NOT NULL,
                 span_end INTEGER NOT NULL,
                 middleware_json TEXT
             );
             CREATE TABLE staged_route_sites (
                 ord INTEGER NOT NULL,
                 ord_in_file INTEGER NOT NULL,
                 line INTEGER NOT NULL,
                 url TEXT NOT NULL,
                 verb TEXT NOT NULL,
                 response_var TEXT,
                 keys_json TEXT NOT NULL,
                 unreadable_count INTEGER NOT NULL
             );",
        )?;
        Ok(Self {
            path,
            conn: Some(conn),
            next_ord: 0,
            clone_coverage: CloneCoverage::default(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.next_ord
    }

    pub fn is_empty(&self) -> bool {
        self.next_ord == 0
    }

    pub fn clone_coverage(&self) -> CloneCoverage {
        self.clone_coverage.clone()
    }

    pub(crate) fn connection(&self) -> &Connection {
        self.conn
            .as_ref()
            .expect("PayloadStagingDb connection present until Drop")
    }

    /// Serializes a bounded batch of extractions in parallel with Rayon and
    /// appends them in deterministic `ord` order in a single SQLite
    /// transaction.
    pub fn stage_batch(&mut self, extractions: &[Extraction]) -> Result<()> {
        self.append_batch(PreparedStagedBatch::prepare(self.next_ord, extractions)?)
    }

    /// Runs `produce` on this thread while another appends what it sends.
    ///
    /// Encoding a batch needs the thread pool and appending it needs one
    /// thread, so the pool can start on the next batch instead of waiting for
    /// SQLite. One batch may wait in between: the writer is the faster side,
    /// and a longer queue would only hold memory. `produce`'s error is returned
    /// before the writer's.
    pub fn append_while<T, E: From<rusqlite::Error>>(
        &mut self,
        produce: impl FnOnce(StagedBatchSender) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        std::thread::scope(|scope| {
            let (sender, batches) = std::sync::mpsc::sync_channel(1);
            let writer = scope.spawn(move || -> Result<()> {
                for batch in batches {
                    self.append_batch(batch)?;
                }
                Ok(())
            });
            let produced = produce(StagedBatchSender(sender));
            let written = writer
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            let produced = produced?;
            written?;
            Ok(produced)
        })
    }

    /// Appends a prepared batch in a single SQLite transaction. Batches are
    /// appended in the order of their files: each starts where the last ended.
    pub fn append_batch(&mut self, batch: PreparedStagedBatch) -> Result<()> {
        let PreparedStagedBatch {
            base_ord,
            files: prepared,
        } = batch;
        if prepared.is_empty() {
            return Ok(());
        }
        if base_ord != self.next_ord {
            return Err(refusal(format!(
                "a staged batch starts at file {base_ord}, but {} file(s) are staged",
                self.next_ord
            )));
        }

        let conn = self
            .conn
            .as_mut()
            .expect("PayloadStagingDb connection present until Drop");
        let tx = conn.transaction()?;
        {
            let mut ins_payload = tx.prepare_cached(
                "INSERT INTO staged_payloads
                    (ord, file_path, content_hash, language, grammar_version, analyzer_version,
                     parse_outcome_json, engine_json, extraction_frame, entry_wiring_json,
                     payload_digest, route_sites_bytes, symbol_count, route_count,
                     clone_block_count, is_secret_file)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            )?;
            let mut ins_node = tx.prepare_cached(
                "INSERT INTO staged_nodes
                    (ord, ord_in_file, name, qualified_name, kind, span_start, span_end,
                     is_exported, body_exact, body_structural, body_nodes, body_sketch,
                     ask_name, ask_qname, ask_doc, ask_body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            )?;
            let mut ins_block = tx.prepare_cached(
                "INSERT INTO staged_clone_blocks
                    (ord, ord_in_file, owner_name, owner_qualified_name, block_kind,
                     span_start, span_end, body_exact, body_structural, body_nodes, body_sketch)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            let mut ins_lit = tx.prepare_cached(
                "INSERT INTO staged_literals
                    (ord, line, span_start, value, qualified_name, symbol_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut ins_route = tx.prepare_cached(
                "INSERT INTO staged_routes
                    (ord, ord_in_file, node_id, path_pattern, http_method, framework,
                     span_start, span_end, middleware_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            let mut ins_site = tx.prepare_cached(
                "INSERT INTO staged_route_sites
                    (ord, ord_in_file, line, url, verb, response_var, keys_json, unreadable_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;

            for file in &prepared {
                self.clone_coverage.signed_symbols += file.signed_symbols;
                self.clone_coverage.unsigned_symbols += file.unsigned_symbols;

                ins_payload.execute(params![
                    file.ord,
                    file.file_path,
                    file.content_hash,
                    file.language,
                    file.grammar_version,
                    file.analyzer_version,
                    file.parse_outcome_json,
                    file.engine_json,
                    file.extraction_frame,
                    file.entry_wiring_json,
                    file.payload_digest.as_slice(),
                    file.route_sites_bytes,
                    file.symbol_count,
                    file.route_count,
                    file.clone_block_count,
                    file.is_secret_file as i32,
                ])?;

                for node in &file.nodes {
                    ins_node.execute(params![
                        file.ord,
                        node.ord_in_file,
                        node.name,
                        node.qualified_name,
                        node.kind,
                        node.span_start,
                        node.span_end,
                        node.is_exported,
                        node.body_exact,
                        node.body_structural,
                        node.body_nodes,
                        node.body_sketch,
                        node.ask_name,
                        node.ask_qname,
                        node.ask_doc,
                        node.ask_body,
                    ])?;
                }

                for block in &file.clone_blocks {
                    ins_block.execute(params![
                        file.ord,
                        block.ord_in_file,
                        block.owner_name,
                        block.owner_qualified_name,
                        block.block_kind,
                        block.span_start,
                        block.span_end,
                        block.body_exact,
                        block.body_structural,
                        block.body_nodes,
                        block.body_sketch,
                    ])?;
                }

                for lit in &file.literals {
                    ins_lit.execute(params![
                        file.ord,
                        lit.line,
                        lit.span_start,
                        lit.value,
                        lit.qualified_name,
                        lit.symbol_name,
                    ])?;
                }

                for route in &file.routes {
                    ins_route.execute(params![
                        file.ord,
                        route.ord_in_file,
                        route.node_id,
                        route.path_pattern,
                        route.http_method,
                        route.framework,
                        route.span_start,
                        route.span_end,
                        route.middleware_json,
                    ])?;
                }

                for site in &file.route_sites {
                    ins_site.execute(params![
                        file.ord,
                        site.ord_in_file,
                        site.line,
                        site.url,
                        site.verb,
                        site.response_var,
                        site.keys_json,
                        site.unreadable_count,
                    ])?;
                }
            }
        }
        tx.commit()?;
        self.next_ord += prepared.len();
        Ok(())
    }

    /// Loads and decompresses a bounded range `[start_ord, start_ord + count)`
    /// of staged durable `Extraction` structs in parallel for Stage 2 chunked
    /// resolution.
    pub fn load_extractions_range(
        &self,
        start_ord: usize,
        count: usize,
    ) -> Result<Vec<Extraction>> {
        if count == 0 || start_ord >= self.next_ord {
            return Ok(Vec::new());
        }
        let end_ord = start_ord.saturating_add(count).min(self.next_ord);
        let conn = self.connection();
        let mut stmt = conn.prepare_cached(
            "SELECT file_path, extraction_frame
               FROM staged_payloads
              WHERE ord >= ?1 AND ord < ?2
              ORDER BY ord",
        )?;
        let raw_frames: Vec<(String, Vec<u8>)> = stmt
            .query_map(params![start_ord as i64, end_ord as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<Result<Vec<_>>>()?;

        raw_frames
            .into_par_iter()
            .map(|(file_path, frame)| {
                let json = inflate_json_frame(&frame, &file_path).map_err(refusal)?;
                serde_json::from_str::<Extraction>(&json).map_err(|error| {
                    refusal(format!(
                        "staged extraction decode failed for {file_path}: {error}"
                    ))
                })
            })
            .collect()
    }

    /// Batch-resolve minimum call/reference `span.start_byte` offsets for
    /// `(file_path, caller_symbol, callee_name)` tuples from staged extraction
    /// frames so Stage 3 liveness can attach exact call-site byte offsets even
    /// after [`Extraction::into_liveness_projection`] clears `calls`.
    pub fn lookup_call_site_bytes_batch(&self, queries: &[(&str, &str, &str)]) -> Vec<Option<u32>> {
        if queries.is_empty() {
            return Vec::new();
        }
        let mut by_file: std::collections::HashMap<&str, Vec<(usize, &str, &str)>> =
            std::collections::HashMap::new();
        for (idx, &(file_path, caller_symbol, callee_name)) in queries.iter().enumerate() {
            by_file
                .entry(file_path)
                .or_default()
                .push((idx, caller_symbol, callee_name));
        }

        let conn = self.connection();
        let mut stmt = match conn.prepare_cached(
            "SELECT extraction_frame FROM staged_payloads WHERE file_path = ?1 LIMIT 1",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return vec![None; queries.len()],
        };
        // `(query index, caller, callee)` for each call asked about in a file.
        type FileQueries<'q> = Vec<(usize, &'q str, &'q str)>;
        let mut raw_tasks: Vec<(&str, Vec<u8>, FileQueries<'_>)> =
            Vec::with_capacity(by_file.len());
        for (file_path, file_queries) in by_file {
            let frame_opt: Option<Vec<u8>> = stmt
                .query_row(params![file_path], |row| row.get::<_, Vec<u8>>(0))
                .ok();
            if let Some(frame) = frame_opt {
                raw_tasks.push((file_path, frame, file_queries));
            }
        }
        drop(stmt);

        let per_file: Vec<Vec<(usize, Option<u32>)>> = raw_tasks
            .into_par_iter()
            .map(|(file_path, frame, file_queries)| {
                let Ok(json) = inflate_json_frame(&frame, file_path) else {
                    return Vec::new();
                };
                let Ok(ext) = serde_json::from_str::<Extraction>(&json) else {
                    return Vec::new();
                };
                file_queries
                    .into_iter()
                    .map(|(idx, caller_symbol, callee_name)| {
                        let call_byte = ext
                            .calls
                            .iter()
                            .filter(|c| {
                                c.callee_name == callee_name
                                    && c.caller_symbol.as_deref() == Some(caller_symbol)
                            })
                            .map(|c| c.span.start_byte)
                            .min()
                            .and_then(|b| u32::try_from(b).ok());
                        let byte = call_byte.or_else(|| {
                            ext.references
                                .iter()
                                .filter(|r| {
                                    r.name == callee_name
                                        && r.enclosing_symbol.as_deref() == Some(caller_symbol)
                                })
                                .map(|r| r.span.start_byte)
                                .min()
                                .and_then(|b| u32::try_from(b).ok())
                        });
                        (idx, byte)
                    })
                    .collect()
            })
            .collect();

        let mut results = vec![None; queries.len()];
        for entries in per_file {
            for (idx, byte) in entries {
                results[idx] = byte;
            }
        }
        results
    }
}

impl Drop for PayloadStagingDb {
    fn drop(&mut self) {
        // Close the SQLite handle before removing the file.
        let _ = self.conn.take();
        let _ = std::fs::remove_file(&self.path);
        // Clean up any sidecar files SQLite might have created.
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = self.path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(sidecar));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_extraction(path: &str) -> Extraction {
        devmap_extract::extract_file(path, "pub fn hello() -> i32 { 1 }\n")
    }

    #[test]
    fn a_new_staging_db_removes_what_a_killed_build_left_and_no_live_one() {
        let dir = tempfile_dir("orphan");
        std::fs::create_dir_all(&dir).expect("create dir");
        // Above the largest pid Linux hands out, so no process has it.
        let orphan = dir.join(".devmap-stage-4194305-0-1.sqlite");
        std::fs::write(&orphan, b"left behind").expect("write orphan");
        let first = PayloadStagingDb::create_in_dir(&dir).expect("create staging db");
        assert!(!orphan.exists());
        let second = PayloadStagingDb::create_in_dir(&dir).expect("create staging db");
        assert!(first.path.exists() && second.path.exists());
        drop((first, second));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_batch_prepared_for_another_position_is_refused() {
        let dir = tempfile_dir("order");
        let mut db = PayloadStagingDb::create_in_dir(&dir).expect("create staging db");
        let files = [sample_extraction("src/a.rs"), sample_extraction("src/b.rs")];
        let second = PreparedStagedBatch::prepare(1, &files[1..]).expect("prepare");
        assert!(db.append_batch(second).is_err());
        assert_eq!(db.len(), 0);
        db.append_batch(PreparedStagedBatch::prepare(0, &files[..1]).expect("prepare"))
            .expect("append first");
        db.append_batch(PreparedStagedBatch::prepare(1, &files[1..]).expect("prepare"))
            .expect("append second");
        let loaded = db.load_extractions_range(0, 2).expect("load range");
        assert_eq!(loaded[1].file_path, "src/b.rs");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_append_stops_the_producer_and_is_the_error_returned() {
        let dir = tempfile_dir("writer");
        let mut db = PayloadStagingDb::create_in_dir(&dir).expect("create staging db");
        let files = [sample_extraction("src/a.rs")];
        let batch = |at| PreparedStagedBatch::prepare(at, &files).expect("prepare");
        let staged: Result<usize> = db.append_while(|rows| {
            assert!(rows.send(batch(0)));
            assert!(rows.send(batch(1)));
            Ok(2)
        });
        assert_eq!(staged.expect("both batches append"), 2);
        assert_eq!(db.len(), 2);
        let refused: Result<()> = db.append_while(|rows| {
            // Not the next position. The writer stops, and a later send says so.
            while rows.send(batch(9)) {}
            Ok(())
        });
        assert!(refused
            .unwrap_err()
            .to_string()
            .contains("starts at file 9"));
        assert_eq!(db.len(), 2);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tempfile_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("devmap-stage-{name}-{}", std::process::id()))
    }

    #[test]
    fn staging_round_trips_and_cleans_up_on_drop() {
        let dir = std::env::temp_dir().join(format!("devmap-stage-test-{}", std::process::id()));
        let staged_path;
        {
            let mut db = PayloadStagingDb::create_in_dir(&dir).expect("create staging db");
            staged_path = db.path().to_path_buf();
            assert!(staged_path.exists());
            db.stage_batch(&[sample_extraction("src/a.rs"), sample_extraction("src/b.rs")])
                .expect("stage batch");
            assert_eq!(db.len(), 2);
            let loaded = db.load_extractions_range(0, 2).expect("load range");
            assert_eq!(loaded.len(), 2);
            assert_eq!(loaded[0].file_path, "src/a.rs");
            assert_eq!(loaded[1].file_path, "src/b.rs");
            assert!(loaded[0].source_code.is_none());
            assert!(!loaded[0].symbols.is_empty());
        }
        assert!(
            !staged_path.exists(),
            "staging db file should be deleted on drop"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
