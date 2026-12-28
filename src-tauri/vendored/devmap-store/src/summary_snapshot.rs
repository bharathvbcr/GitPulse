//! Precomputed per-generation symbol, file-metadata, and bounded unattributed-site
//! summary snapshot stored in `generation_summary_snapshots`.
//!
//! Extends the v33 `generation_edge_snapshots` pattern so `devmap explore`,
//! `neighbors`, and `impact` can answer per-definition language checks,
//! call-blind checks, symbol-name existence checks, and bounded attribution-gap
//! checks in memory from a single zstd-compressed, checksummed blob without
//! scanning `payload_nodes`, `unresolved_rows`, or `file_payloads`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum unattributed sites retained per key (`callee_name`, `source_symbol`,
/// or `source_file`) in a precomputed generation summary snapshot.
///
/// Shared with `devmap-query`'s `RADIUS_SITES_PER_KEY` so the precomputed cap
/// and the query-time cap cannot drift.
pub const SUMMARY_UNATTRIBUTED_SITES_PER_KEY: usize = 4;

/// Binary format version for `generation_summary_snapshots.snapshot_blob`.
pub const SUMMARY_SNAPSHOT_FORMAT_VERSION: u32 = 1;

const SUMMARY_SNAPSHOT_MAGIC: [u8; 4] = *b"DMSS";

/// Upper bound on the decompressed size of a stored summary snapshot blob.
/// Bounds allocation against hostile or corrupted frame headers.
const MAX_SUMMARY_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;

/// Top bit of a packed `u32` site entry indicating `receiver` contains `"::"`.
const QUALIFIED_PATH_BIT: u32 = 1 << 31;
const ID_MASK: u32 = !QUALIFIED_PATH_BIT;

const FLAG_IS_CLEAN: u8 = 1 << 0;
const FLAG_IS_CALL_BLIND: u8 = 1 << 1;

/// Compact per-file metadata stored for each live file in a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileMetaEntry {
    file_id: u32,
    language_id: u16,
    display_language_id: u16,
    flags: u8,
}

/// Borrowed view of a live file's precomputed metadata from a
/// [`GenerationSummarySnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SummaryFileMeta<'a> {
    /// Raw stored language string (e.g. `"c"`, `"rust"`, `"python"`).
    pub language: &'a str,
    /// Display/code language string (equals `code_language_of(language, engine)`
    /// when `language == "c"`, otherwise equals `language`).
    pub display_language: &'a str,
    /// Whether `parse_outcome` was `ParseOutcome::Clean`.
    pub is_clean: bool,
    /// Whether `devmap_extract::model::is_call_blind(language, engine, parse_outcome)` is true.
    pub is_call_blind: bool,
}

/// Borrowed view of one precomputed unattributed call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SummaryUnattributedSite<'a> {
    pub source_file: &'a str,
    pub callee_name: &'a str,
    /// Whether `receiver` was `Some(r)` with `r.contains("::")`.
    pub receiver_is_qualified_path: bool,
}

/// Input record for one live file when constructing a [`GenerationSummarySnapshot`].
#[derive(Clone, Debug)]
pub struct SummaryFileInput {
    pub path: String,
    pub language: String,
    pub display_language: String,
    pub is_clean: bool,
    pub is_call_blind: bool,
}

/// Input record for one unattributed unresolved call site when constructing a
/// [`GenerationSummarySnapshot`].
#[derive(Clone, Copy, Debug)]
pub struct SummaryUnresolvedInput<'a> {
    pub source_file: &'a str,
    pub source_symbol: &'a str,
    pub callee_name: &'a str,
    pub receiver: Option<&'a str>,
    pub is_explained: bool,
}

/// Precomputed per-generation summary of distinct live symbol names, live file
/// language/call-blind metadata, and bounded top-N unattributed call sites.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenerationSummarySnapshot {
    generation_id: u32,
    /// Sorted, deduplicated file paths (all live files + any site `source_file`).
    files: Vec<String>,
    /// Deduplicated language strings referenced by `live_files`.
    languages: Vec<String>,
    /// Sorted, deduplicated live symbol names (`payload_nodes.name`).
    symbol_names: Vec<String>,
    /// Sorted, deduplicated `callee_name`s appearing in unattributed sites.
    callee_names: Vec<String>,
    /// Sorted, deduplicated `source_symbol`s appearing in unattributed sites.
    source_symbols: Vec<String>,
    /// Per-live-file metadata, strictly sorted by `file_id`.
    live_files: Vec<FileMetaEntry>,
    /// CSR offsets into `by_callee_sites` (len == `callee_names.len() + 1`).
    by_callee_offsets: Vec<u32>,
    /// Bitset of length `(callee_names.len() + 7) / 8`: bit `i` set iff
    /// `callee_names[i]` had more than `SUMMARY_UNATTRIBUTED_SITES_PER_KEY` sites.
    by_callee_truncated: Vec<u8>,
    /// Packed `(file_id | (is_qualified_path << 31))`.
    by_callee_sites: Vec<u32>,
    /// CSR offsets into `by_source_symbol_sites` (len == `source_symbols.len() + 1`).
    by_source_symbol_offsets: Vec<u32>,
    /// Bitset of length `(source_symbols.len() + 7) / 8`.
    by_source_symbol_truncated: Vec<u8>,
    /// `(file_id | (is_qualified_path << 31), callee_id)`.
    by_source_symbol_sites: Vec<(u32, u32)>,
    /// CSR offsets into `by_source_file_sites` (len == `files.len() + 1`).
    by_source_file_offsets: Vec<u32>,
    /// Bitset of length `(files.len() + 7) / 8`.
    by_source_file_truncated: Vec<u8>,
    /// Packed `(callee_id | (is_qualified_path << 31))`.
    by_source_file_sites: Vec<u32>,
}

/// Maintains at most `SUMMARY_UNATTRIBUTED_SITES_PER_KEY` indices sorted by
/// `(source_file, source_symbol, ord)` plus a `truncated` flag.
#[derive(Default)]
struct BoundedTopSites {
    indices: Vec<usize>,
    truncated: bool,
}

impl BoundedTopSites {
    fn push(&mut self, ord: usize, inputs: &[SummaryUnresolvedInput<'_>]) {
        let key_of = |idx: usize| {
            let item = &inputs[idx];
            (item.source_file, item.source_symbol, idx)
        };
        let new_key = key_of(ord);
        if self.indices.len() == SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
            self.truncated = true;
            // Fast path: inputs are usually emitted in sorted file order, so
            // most items after the cap are >= the current largest element.
            if let Some(&last) = self.indices.last() {
                if new_key >= key_of(last) {
                    return;
                }
            }
            let pos = self
                .indices
                .binary_search_by(|&existing| key_of(existing).cmp(&new_key))
                .unwrap_or_else(|p| p);
            if pos < SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
                self.indices.insert(pos, ord);
                self.indices.truncate(SUMMARY_UNATTRIBUTED_SITES_PER_KEY);
            }
        } else {
            let pos = self
                .indices
                .binary_search_by(|&existing| key_of(existing).cmp(&new_key))
                .unwrap_or_else(|p| p);
            self.indices.insert(pos, ord);
        }
    }
}

impl GenerationSummarySnapshot {
    /// Build a generation summary snapshot from live files, distinct live
    /// symbol names, and the generation's unresolved references.
    pub fn build(
        generation_id: u32,
        live_file_inputs: &[SummaryFileInput],
        live_symbol_names: BTreeSet<String>,
        unresolved: &[SummaryUnresolvedInput<'_>],
    ) -> Result<Self, String> {
        // Fast membership check for receiver-qualified unresolved sites.
        let symbol_set: HashSet<&str> = live_symbol_names.iter().map(String::as_str).collect();

        let mut by_callee_map: HashMap<&str, BoundedTopSites> = HashMap::new();
        let mut by_source_symbol_map: HashMap<&str, BoundedTopSites> = HashMap::new();
        let mut by_source_file_map: HashMap<&str, BoundedTopSites> = HashMap::new();

        for (ord, site) in unresolved.iter().enumerate() {
            if site.is_explained
                || (site.receiver.is_some() && !symbol_set.contains(site.callee_name))
            {
                continue;
            }
            by_callee_map
                .entry(site.callee_name)
                .or_default()
                .push(ord, unresolved);
            by_source_symbol_map
                .entry(site.source_symbol)
                .or_default()
                .push(ord, unresolved);
            by_source_file_map
                .entry(site.source_file)
                .or_default()
                .push(ord, unresolved);
        }

        // Collect and sort all file paths (live files + any site source_file).
        let mut file_set: BTreeSet<&str> = BTreeSet::new();
        for f in live_file_inputs {
            file_set.insert(f.path.as_str());
        }
        for path in by_source_file_map.keys() {
            file_set.insert(*path);
        }
        if file_set.len() > ID_MASK as usize {
            return Err("file count exceeds 31-bit snapshot index limit".to_string());
        }
        let files: Vec<String> = file_set.into_iter().map(str::to_string).collect();
        let file_id_of: HashMap<&str, u32> = files
            .iter()
            .enumerate()
            .map(|(idx, s)| (s.as_str(), idx as u32))
            .collect();

        // Intern languages.
        let mut lang_map: BTreeMap<String, u16> = BTreeMap::new();
        let mut languages: Vec<String> = Vec::new();
        let mut get_lang_id = |lang: &str| -> Result<u16, String> {
            if let Some(&id) = lang_map.get(lang) {
                return Ok(id);
            }
            let id = u16::try_from(languages.len())
                .map_err(|_| "language count exceeds u16::MAX".to_string())?;
            languages.push(lang.to_string());
            lang_map.insert(lang.to_string(), id);
            Ok(id)
        };

        let mut live_files: Vec<FileMetaEntry> = Vec::with_capacity(live_file_inputs.len());
        for f in live_file_inputs {
            let file_id = file_id_of[f.path.as_str()];
            let language_id = get_lang_id(&f.language)?;
            let display_language_id = get_lang_id(&f.display_language)?;
            let mut flags = 0u8;
            if f.is_clean {
                flags |= FLAG_IS_CLEAN;
            }
            if f.is_call_blind {
                flags |= FLAG_IS_CALL_BLIND;
            }
            live_files.push(FileMetaEntry {
                file_id,
                language_id,
                display_language_id,
                flags,
            });
        }
        live_files.sort_by_key(|e| e.file_id);
        live_files.dedup_by_key(|e| e.file_id);

        // Sorted distinct live symbol names.
        let symbol_names: Vec<String> = live_symbol_names.into_iter().collect();

        // Collect all callee names referenced by any bounded site table.
        let mut callee_set: BTreeSet<&str> = BTreeSet::new();
        for name in by_callee_map.keys() {
            callee_set.insert(*name);
        }
        for top in by_source_symbol_map.values() {
            for &ord in &top.indices {
                callee_set.insert(unresolved[ord].callee_name);
            }
        }
        for top in by_source_file_map.values() {
            for &ord in &top.indices {
                callee_set.insert(unresolved[ord].callee_name);
            }
        }
        if callee_set.len() > ID_MASK as usize {
            return Err("callee name count exceeds 31-bit snapshot index limit".to_string());
        }
        let callee_names: Vec<String> = callee_set.into_iter().map(str::to_string).collect();
        let callee_id_of: HashMap<&str, u32> = callee_names
            .iter()
            .enumerate()
            .map(|(idx, s)| (s.as_str(), idx as u32))
            .collect();

        // Build `by_callee` CSR arrays.
        let mut by_callee_offsets: Vec<u32> = Vec::with_capacity(callee_names.len() + 1);
        let mut by_callee_truncated: Vec<u8> = vec![0u8; callee_names.len().div_ceil(8)];
        let mut by_callee_sites: Vec<u32> = Vec::new();
        by_callee_offsets.push(0);
        for (idx, callee) in callee_names.iter().enumerate() {
            if let Some(top) = by_callee_map.get(callee.as_str()) {
                if top.truncated {
                    by_callee_truncated[idx / 8] |= 1u8 << (idx % 8);
                }
                for &ord in &top.indices {
                    let site = &unresolved[ord];
                    let file_id = file_id_of[site.source_file];
                    let qual_bit = if site.receiver.is_some_and(|r| r.contains("::")) {
                        QUALIFIED_PATH_BIT
                    } else {
                        0
                    };
                    by_callee_sites.push(file_id | qual_bit);
                }
            }
            let offset = u32::try_from(by_callee_sites.len())
                .map_err(|_| "by_callee_sites exceeds u32::MAX".to_string())?;
            by_callee_offsets.push(offset);
        }

        // Build `by_source_symbol` CSR arrays.
        let mut source_symbols: Vec<String> = by_source_symbol_map
            .keys()
            .map(|s| (*s).to_string())
            .collect();
        source_symbols.sort();
        let mut by_source_symbol_offsets: Vec<u32> = Vec::with_capacity(source_symbols.len() + 1);
        let mut by_source_symbol_truncated: Vec<u8> = vec![0u8; source_symbols.len().div_ceil(8)];
        let mut by_source_symbol_sites: Vec<(u32, u32)> = Vec::new();
        by_source_symbol_offsets.push(0);
        for (idx, sym) in source_symbols.iter().enumerate() {
            if let Some(top) = by_source_symbol_map.get(sym.as_str()) {
                if top.truncated {
                    by_source_symbol_truncated[idx / 8] |= 1u8 << (idx % 8);
                }
                for &ord in &top.indices {
                    let site = &unresolved[ord];
                    let file_id = file_id_of[site.source_file];
                    let callee_id = callee_id_of[site.callee_name];
                    let qual_bit = if site.receiver.is_some_and(|r| r.contains("::")) {
                        QUALIFIED_PATH_BIT
                    } else {
                        0
                    };
                    by_source_symbol_sites.push((file_id | qual_bit, callee_id));
                }
            }
            let offset = u32::try_from(by_source_symbol_sites.len())
                .map_err(|_| "by_source_symbol_sites exceeds u32::MAX".to_string())?;
            by_source_symbol_offsets.push(offset);
        }

        // Build `by_source_file` CSR arrays.
        let mut by_source_file_offsets: Vec<u32> = Vec::with_capacity(files.len() + 1);
        let mut by_source_file_truncated: Vec<u8> = vec![0u8; files.len().div_ceil(8)];
        let mut by_source_file_sites: Vec<u32> = Vec::new();
        by_source_file_offsets.push(0);
        for (idx, path) in files.iter().enumerate() {
            if let Some(top) = by_source_file_map.get(path.as_str()) {
                if top.truncated {
                    by_source_file_truncated[idx / 8] |= 1u8 << (idx % 8);
                }
                for &ord in &top.indices {
                    let site = &unresolved[ord];
                    let callee_id = callee_id_of[site.callee_name];
                    let qual_bit = if site.receiver.is_some_and(|r| r.contains("::")) {
                        QUALIFIED_PATH_BIT
                    } else {
                        0
                    };
                    by_source_file_sites.push(callee_id | qual_bit);
                }
            }
            let offset = u32::try_from(by_source_file_sites.len())
                .map_err(|_| "by_source_file_sites exceeds u32::MAX".to_string())?;
            by_source_file_offsets.push(offset);
        }

        Ok(Self {
            generation_id,
            files,
            languages,
            symbol_names,
            callee_names,
            source_symbols,
            live_files,
            by_callee_offsets,
            by_callee_truncated,
            by_callee_sites,
            by_source_symbol_offsets,
            by_source_symbol_truncated,
            by_source_symbol_sites,
            by_source_file_offsets,
            by_source_file_truncated,
            by_source_file_sites,
        })
    }

    /// Generation ID this summary snapshot describes.
    pub fn generation_id(&self) -> u32 {
        self.generation_id
    }

    /// Number of distinct live symbol names in this generation.
    pub fn symbol_name_count(&self) -> usize {
        self.symbol_names.len()
    }
}

/// Compact interned record for one retained unattributed site in
/// [`GenerationSummarySnapshotBuilder`].
#[derive(Clone, Copy, Debug)]
struct StreamedSummarySite {
    file_raw_id: u32,
    source_symbol_raw_id: u32,
    callee_raw_id: u32,
    ord: usize,
    is_qualified_path: bool,
}

#[derive(Default)]
struct BoundedStreamedTopSites {
    entries: Vec<StreamedSummarySite>,
    truncated: bool,
}

impl BoundedStreamedTopSites {
    fn push(
        &mut self,
        entry: StreamedSummarySite,
        files_raw: &[String],
        source_symbols_raw: &[String],
    ) {
        let key_of = |e: &StreamedSummarySite| {
            (
                files_raw[e.file_raw_id as usize].as_str(),
                source_symbols_raw[e.source_symbol_raw_id as usize].as_str(),
                e.ord,
            )
        };
        let new_key = key_of(&entry);
        if self.entries.len() == SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
            self.truncated = true;
            if let Some(last) = self.entries.last() {
                if new_key >= key_of(last) {
                    return;
                }
            }
            let pos = self
                .entries
                .binary_search_by(|existing| key_of(existing).cmp(&new_key))
                .unwrap_or_else(|p| p);
            if pos < SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
                self.entries.insert(pos, entry);
                self.entries.truncate(SUMMARY_UNATTRIBUTED_SITES_PER_KEY);
            }
        } else {
            let pos = self
                .entries
                .binary_search_by(|existing| key_of(existing).cmp(&new_key))
                .unwrap_or_else(|p| p);
            self.entries.insert(pos, entry);
        }
    }
}

/// Streaming builder for [`GenerationSummarySnapshot`] that ingests unresolved
/// references in bounded chunks without allocating a full-corpus
/// `Vec<SummaryUnresolvedInput>`.
///
/// Produces a [`GenerationSummarySnapshot`] identical to
/// [`GenerationSummarySnapshot::build`].
pub struct GenerationSummarySnapshotBuilder {
    generation_id: u32,
    live_file_inputs: Vec<SummaryFileInput>,
    live_symbol_names: BTreeSet<String>,
    symbol_set: HashSet<String>,
    files_raw: Vec<String>,
    file_raw_ids: HashMap<String, u32>,
    callees_raw: Vec<String>,
    callee_raw_ids: HashMap<String, u32>,
    source_symbols_raw: Vec<String>,
    source_symbol_raw_ids: HashMap<String, u32>,
    by_callee_map: HashMap<u32, BoundedStreamedTopSites>,
    by_source_symbol_map: HashMap<u32, BoundedStreamedTopSites>,
    by_source_file_map: HashMap<u32, BoundedStreamedTopSites>,
    next_ord: usize,
}

impl GenerationSummarySnapshotBuilder {
    pub fn new(
        generation_id: u32,
        live_file_inputs: Vec<SummaryFileInput>,
        live_symbol_names: BTreeSet<String>,
    ) -> Self {
        let symbol_set: HashSet<String> = live_symbol_names.iter().cloned().collect();
        Self {
            generation_id,
            live_file_inputs,
            live_symbol_names,
            symbol_set,
            files_raw: Vec::new(),
            file_raw_ids: HashMap::new(),
            callees_raw: Vec::new(),
            callee_raw_ids: HashMap::new(),
            source_symbols_raw: Vec::new(),
            source_symbol_raw_ids: HashMap::new(),
            by_callee_map: HashMap::new(),
            by_source_symbol_map: HashMap::new(),
            by_source_file_map: HashMap::new(),
            next_ord: 0,
        }
    }

    fn intern(table: &mut Vec<String>, map: &mut HashMap<String, u32>, value: &str) -> u32 {
        if let Some(&id) = map.get(value) {
            return id;
        }
        let id = table.len() as u32;
        table.push(value.to_string());
        map.insert(value.to_string(), id);
        id
    }

    /// Ingest one unresolved site into the streaming summary builder.
    pub fn push_site(&mut self, site: SummaryUnresolvedInput<'_>) {
        let ord = self.next_ord;
        self.next_ord += 1;

        if site.is_explained
            || (site.receiver.is_some() && !self.symbol_set.contains(site.callee_name))
        {
            return;
        }

        let file_raw_id = Self::intern(
            &mut self.files_raw,
            &mut self.file_raw_ids,
            site.source_file,
        );
        let source_symbol_raw_id = Self::intern(
            &mut self.source_symbols_raw,
            &mut self.source_symbol_raw_ids,
            site.source_symbol,
        );
        let callee_raw_id = Self::intern(
            &mut self.callees_raw,
            &mut self.callee_raw_ids,
            site.callee_name,
        );
        let entry = StreamedSummarySite {
            file_raw_id,
            source_symbol_raw_id,
            callee_raw_id,
            ord,
            is_qualified_path: site.receiver.is_some_and(|r| r.contains("::")),
        };

        self.by_callee_map.entry(callee_raw_id).or_default().push(
            entry,
            &self.files_raw,
            &self.source_symbols_raw,
        );
        self.by_source_symbol_map
            .entry(source_symbol_raw_id)
            .or_default()
            .push(entry, &self.files_raw, &self.source_symbols_raw);
        self.by_source_file_map
            .entry(file_raw_id)
            .or_default()
            .push(entry, &self.files_raw, &self.source_symbols_raw);
    }

    /// Finalize the builder into a [`GenerationSummarySnapshot`].
    pub fn finish(self) -> Result<GenerationSummarySnapshot, String> {
        let mut file_set: BTreeSet<&str> = BTreeSet::new();
        for f in &self.live_file_inputs {
            file_set.insert(f.path.as_str());
        }
        for &raw_id in self.by_source_file_map.keys() {
            file_set.insert(self.files_raw[raw_id as usize].as_str());
        }
        if file_set.len() > ID_MASK as usize {
            return Err("file count exceeds 31-bit snapshot index limit".to_string());
        }
        let files: Vec<String> = file_set.into_iter().map(str::to_string).collect();
        let file_id_of: HashMap<&str, u32> = files
            .iter()
            .enumerate()
            .map(|(idx, s)| (s.as_str(), idx as u32))
            .collect();

        let mut lang_map: BTreeMap<String, u16> = BTreeMap::new();
        let mut languages: Vec<String> = Vec::new();
        let mut get_lang_id = |lang: &str| -> Result<u16, String> {
            if let Some(&id) = lang_map.get(lang) {
                return Ok(id);
            }
            let id = u16::try_from(languages.len())
                .map_err(|_| "language count exceeds u16::MAX".to_string())?;
            languages.push(lang.to_string());
            lang_map.insert(lang.to_string(), id);
            Ok(id)
        };

        let mut live_files: Vec<FileMetaEntry> = Vec::with_capacity(self.live_file_inputs.len());
        for f in &self.live_file_inputs {
            let file_id = file_id_of[f.path.as_str()];
            let language_id = get_lang_id(&f.language)?;
            let display_language_id = get_lang_id(&f.display_language)?;
            let mut flags = 0u8;
            if f.is_clean {
                flags |= FLAG_IS_CLEAN;
            }
            if f.is_call_blind {
                flags |= FLAG_IS_CALL_BLIND;
            }
            live_files.push(FileMetaEntry {
                file_id,
                language_id,
                display_language_id,
                flags,
            });
        }
        live_files.sort_by_key(|e| e.file_id);
        live_files.dedup_by_key(|e| e.file_id);

        let symbol_names: Vec<String> = self.live_symbol_names.into_iter().collect();

        let mut callee_set: BTreeSet<&str> = BTreeSet::new();
        for &raw_id in self.by_callee_map.keys() {
            callee_set.insert(self.callees_raw[raw_id as usize].as_str());
        }
        for top in self.by_source_symbol_map.values() {
            for entry in &top.entries {
                callee_set.insert(self.callees_raw[entry.callee_raw_id as usize].as_str());
            }
        }
        for top in self.by_source_file_map.values() {
            for entry in &top.entries {
                callee_set.insert(self.callees_raw[entry.callee_raw_id as usize].as_str());
            }
        }
        if callee_set.len() > ID_MASK as usize {
            return Err("callee name count exceeds 31-bit snapshot index limit".to_string());
        }
        let callee_names: Vec<String> = callee_set.into_iter().map(str::to_string).collect();
        let callee_id_of: HashMap<&str, u32> = callee_names
            .iter()
            .enumerate()
            .map(|(idx, s)| (s.as_str(), idx as u32))
            .collect();

        let mut by_callee_offsets: Vec<u32> = Vec::with_capacity(callee_names.len() + 1);
        let mut by_callee_truncated: Vec<u8> = vec![0u8; callee_names.len().div_ceil(8)];
        let mut by_callee_sites: Vec<u32> = Vec::new();
        by_callee_offsets.push(0);
        for (idx, callee) in callee_names.iter().enumerate() {
            if let Some(&raw_id) = self.callee_raw_ids.get(callee.as_str()) {
                if let Some(top) = self.by_callee_map.get(&raw_id) {
                    if top.truncated {
                        by_callee_truncated[idx / 8] |= 1u8 << (idx % 8);
                    }
                    for entry in &top.entries {
                        let file_id =
                            file_id_of[self.files_raw[entry.file_raw_id as usize].as_str()];
                        let qual_bit = if entry.is_qualified_path {
                            QUALIFIED_PATH_BIT
                        } else {
                            0
                        };
                        by_callee_sites.push(file_id | qual_bit);
                    }
                }
            }
            let offset = u32::try_from(by_callee_sites.len())
                .map_err(|_| "by_callee_sites exceeds u32::MAX".to_string())?;
            by_callee_offsets.push(offset);
        }

        let mut source_symbols: Vec<String> = self
            .by_source_symbol_map
            .keys()
            .map(|&raw_id| self.source_symbols_raw[raw_id as usize].clone())
            .collect();
        source_symbols.sort();
        let mut by_source_symbol_offsets: Vec<u32> = Vec::with_capacity(source_symbols.len() + 1);
        let mut by_source_symbol_truncated: Vec<u8> = vec![0u8; source_symbols.len().div_ceil(8)];
        let mut by_source_symbol_sites: Vec<(u32, u32)> = Vec::new();
        by_source_symbol_offsets.push(0);
        for (idx, sym) in source_symbols.iter().enumerate() {
            if let Some(&raw_id) = self.source_symbol_raw_ids.get(sym.as_str()) {
                if let Some(top) = self.by_source_symbol_map.get(&raw_id) {
                    if top.truncated {
                        by_source_symbol_truncated[idx / 8] |= 1u8 << (idx % 8);
                    }
                    for entry in &top.entries {
                        let file_id =
                            file_id_of[self.files_raw[entry.file_raw_id as usize].as_str()];
                        let callee_id =
                            callee_id_of[self.callees_raw[entry.callee_raw_id as usize].as_str()];
                        let qual_bit = if entry.is_qualified_path {
                            QUALIFIED_PATH_BIT
                        } else {
                            0
                        };
                        by_source_symbol_sites.push((file_id | qual_bit, callee_id));
                    }
                }
            }
            let offset = u32::try_from(by_source_symbol_sites.len())
                .map_err(|_| "by_source_symbol_sites exceeds u32::MAX".to_string())?;
            by_source_symbol_offsets.push(offset);
        }

        let mut by_source_file_offsets: Vec<u32> = Vec::with_capacity(files.len() + 1);
        let mut by_source_file_truncated: Vec<u8> = vec![0u8; files.len().div_ceil(8)];
        let mut by_source_file_sites: Vec<u32> = Vec::new();
        by_source_file_offsets.push(0);
        for (idx, path) in files.iter().enumerate() {
            if let Some(&raw_id) = self.file_raw_ids.get(path.as_str()) {
                if let Some(top) = self.by_source_file_map.get(&raw_id) {
                    if top.truncated {
                        by_source_file_truncated[idx / 8] |= 1u8 << (idx % 8);
                    }
                    for entry in &top.entries {
                        let callee_id =
                            callee_id_of[self.callees_raw[entry.callee_raw_id as usize].as_str()];
                        let qual_bit = if entry.is_qualified_path {
                            QUALIFIED_PATH_BIT
                        } else {
                            0
                        };
                        by_source_file_sites.push(callee_id | qual_bit);
                    }
                }
            }
            let offset = u32::try_from(by_source_file_sites.len())
                .map_err(|_| "by_source_file_sites exceeds u32::MAX".to_string())?;
            by_source_file_offsets.push(offset);
        }

        Ok(GenerationSummarySnapshot {
            generation_id: self.generation_id,
            files,
            languages,
            symbol_names,
            callee_names,
            source_symbols,
            live_files,
            by_callee_offsets,
            by_callee_truncated,
            by_callee_sites,
            by_source_symbol_offsets,
            by_source_symbol_truncated,
            by_source_symbol_sites,
            by_source_file_offsets,
            by_source_file_truncated,
            by_source_file_sites,
        })
    }
}

impl GenerationSummarySnapshot {
    /// Number of live files with metadata in this generation.
    pub fn live_file_count(&self) -> usize {
        self.live_files.len()
    }

    /// Whether `name` is a live symbol name in `generation_nodes` at this generation.
    pub fn contains_symbol_name(&self, name: &str) -> bool {
        self.symbol_names
            .binary_search_by(|s| s.as_str().cmp(name))
            .is_ok()
    }

    /// Look up compact language and call-blind metadata for a live file path.
    pub fn file_meta(&self, path: &str) -> Option<SummaryFileMeta<'_>> {
        let file_id = self.files.binary_search_by(|s| s.as_str().cmp(path)).ok()? as u32;
        let idx = self
            .live_files
            .binary_search_by_key(&file_id, |e| e.file_id)
            .ok()?;
        let entry = self.live_files[idx];
        Some(SummaryFileMeta {
            language: &self.languages[usize::from(entry.language_id)],
            display_language: &self.languages[usize::from(entry.display_language_id)],
            is_clean: (entry.flags & FLAG_IS_CLEAN) != 0,
            is_call_blind: (entry.flags & FLAG_IS_CALL_BLIND) != 0,
        })
    }

    /// Iterate over all live files and their metadata (used during incremental
    /// commits to carry forward unchanged files without reading `file_payloads`).
    pub fn iter_live_files(&self) -> impl Iterator<Item = (&str, SummaryFileMeta<'_>)> {
        self.live_files.iter().map(|entry| {
            let path = self.files[entry.file_id as usize].as_str();
            let meta = SummaryFileMeta {
                language: &self.languages[usize::from(entry.language_id)],
                display_language: &self.languages[usize::from(entry.display_language_id)],
                is_clean: (entry.flags & FLAG_IS_CLEAN) != 0,
                is_call_blind: (entry.flags & FLAG_IS_CALL_BLIND) != 0,
            };
            (path, meta)
        })
    }

    /// Bounded top-N unattributed sites naming `callee_name`, plus truncation flag.
    pub fn unattributed_by_callee(
        &self,
        callee_name: &str,
    ) -> (Vec<SummaryUnattributedSite<'_>>, bool) {
        let Ok(idx) = self
            .callee_names
            .binary_search_by(|s| s.as_str().cmp(callee_name))
        else {
            return (Vec::new(), false);
        };
        let start = self.by_callee_offsets[idx] as usize;
        let end = self.by_callee_offsets[idx + 1] as usize;
        let truncated = (self.by_callee_truncated[idx / 8] & (1u8 << (idx % 8))) != 0;
        let callee = self.callee_names[idx].as_str();
        let sites = self.by_callee_sites[start..end]
            .iter()
            .map(|&packed| SummaryUnattributedSite {
                source_file: self.files[(packed & ID_MASK) as usize].as_str(),
                callee_name: callee,
                receiver_is_qualified_path: (packed & QUALIFIED_PATH_BIT) != 0,
            })
            .collect();
        (sites, truncated)
    }

    /// Bounded top-N unattributed sites within `source_symbol`, plus truncation flag.
    pub fn unattributed_by_source_symbol(
        &self,
        source_symbol: &str,
    ) -> (Vec<SummaryUnattributedSite<'_>>, bool) {
        let Ok(idx) = self
            .source_symbols
            .binary_search_by(|s| s.as_str().cmp(source_symbol))
        else {
            return (Vec::new(), false);
        };
        let start = self.by_source_symbol_offsets[idx] as usize;
        let end = self.by_source_symbol_offsets[idx + 1] as usize;
        let truncated = (self.by_source_symbol_truncated[idx / 8] & (1u8 << (idx % 8))) != 0;
        let sites = self.by_source_symbol_sites[start..end]
            .iter()
            .map(|&(packed_file, callee_id)| SummaryUnattributedSite {
                source_file: self.files[(packed_file & ID_MASK) as usize].as_str(),
                callee_name: self.callee_names[callee_id as usize].as_str(),
                receiver_is_qualified_path: (packed_file & QUALIFIED_PATH_BIT) != 0,
            })
            .collect();
        (sites, truncated)
    }

    /// Bounded top-N unattributed sites in `source_file`, plus truncation flag.
    pub fn unattributed_by_source_file(
        &self,
        source_file: &str,
    ) -> (Vec<SummaryUnattributedSite<'_>>, bool) {
        let Ok(idx) = self.files.binary_search_by(|s| s.as_str().cmp(source_file)) else {
            return (Vec::new(), false);
        };
        let start = self.by_source_file_offsets[idx] as usize;
        let end = self.by_source_file_offsets[idx + 1] as usize;
        let truncated = (self.by_source_file_truncated[idx / 8] & (1u8 << (idx % 8))) != 0;
        let path = self.files[idx].as_str();
        let sites = self.by_source_file_sites[start..end]
            .iter()
            .map(|&packed| SummaryUnattributedSite {
                source_file: path,
                callee_name: self.callee_names[(packed & ID_MASK) as usize].as_str(),
                receiver_is_qualified_path: (packed & QUALIFIED_PATH_BIT) != 0,
            })
            .collect();
        (sites, truncated)
    }

    /// Encode into a checksummed zstd-compressed binary blob keyed to `generation_id`.
    pub fn encode_snapshot(&self) -> Result<Vec<u8>, String> {
        let sites_per_key = u32::try_from(SUMMARY_UNATTRIBUTED_SITES_PER_KEY)
            .map_err(|_| "sites_per_key exceeds u32::MAX".to_string())?;
        let mut raw = Vec::with_capacity(4096);
        raw.extend_from_slice(&SUMMARY_SNAPSHOT_MAGIC);
        raw.extend_from_slice(&SUMMARY_SNAPSHOT_FORMAT_VERSION.to_le_bytes());
        raw.extend_from_slice(&self.generation_id.to_le_bytes());
        raw.extend_from_slice(&sites_per_key.to_le_bytes());

        write_string_table(&mut raw, &self.files)?;
        write_string_table(&mut raw, &self.languages)?;
        write_string_table(&mut raw, &self.symbol_names)?;
        write_string_table(&mut raw, &self.callee_names)?;
        write_string_table(&mut raw, &self.source_symbols)?;

        // Live file metadata entries.
        let live_count = u32::try_from(self.live_files.len())
            .map_err(|_| "live file count exceeds u32::MAX".to_string())?;
        raw.extend_from_slice(&live_count.to_le_bytes());
        for entry in &self.live_files {
            raw.extend_from_slice(&entry.file_id.to_le_bytes());
            raw.extend_from_slice(&entry.language_id.to_le_bytes());
            raw.extend_from_slice(&entry.display_language_id.to_le_bytes());
            raw.push(entry.flags);
        }

        // `by_callee`
        write_u32_vec(&mut raw, &self.by_callee_offsets)?;
        write_bytes(&mut raw, &self.by_callee_truncated)?;
        write_u32_vec(&mut raw, &self.by_callee_sites)?;

        // `by_source_symbol`
        write_u32_vec(&mut raw, &self.by_source_symbol_offsets)?;
        write_bytes(&mut raw, &self.by_source_symbol_truncated)?;
        let sym_site_count = u32::try_from(self.by_source_symbol_sites.len())
            .map_err(|_| "by_source_symbol_sites exceeds u32::MAX".to_string())?;
        raw.extend_from_slice(&sym_site_count.to_le_bytes());
        for &(packed_file, callee_id) in &self.by_source_symbol_sites {
            raw.extend_from_slice(&packed_file.to_le_bytes());
            raw.extend_from_slice(&callee_id.to_le_bytes());
        }

        // `by_source_file`
        write_u32_vec(&mut raw, &self.by_source_file_offsets)?;
        write_bytes(&mut raw, &self.by_source_file_truncated)?;
        write_u32_vec(&mut raw, &self.by_source_file_sites)?;

        if raw.len() > MAX_SUMMARY_SNAPSHOT_BYTES {
            return Err(format!(
                "summary snapshot raw size {} exceeds {MAX_SUMMARY_SNAPSHOT_BYTES}-byte limit",
                raw.len()
            ));
        }

        let mut compressor = zstd::bulk::Compressor::new(crate::payload_codec::SNAPSHOT_ZSTD_LEVEL)
            .map_err(|err| format!("zstd compressor init failed: {err}"))?;
        compressor
            .include_checksum(true)
            .map_err(|err| format!("zstd checksum enable failed: {err}"))?;
        compressor
            .compress(&raw)
            .map_err(|err| format!("zstd summary snapshot compress failed: {err}"))
    }

    /// Fast path when file metadata, distinct symbol names, and unattributed
    /// unresolved call sites are unchanged between `expected_prev_gen` and
    /// `new_gen`: validates the compressed `DMSS` header, updates the 4-byte
    /// `generation_id`, and recompresses with a fresh zstd checksum.
    pub fn patch_snapshot_header_generation(
        compressed: &[u8],
        expected_prev_gen: u32,
        new_gen: u32,
    ) -> Result<Vec<u8>, String> {
        let declared = zstd::zstd_safe::get_frame_content_size(compressed)
            .map_err(|_| "corrupt zstd frame header in summary snapshot".to_string())?
            .ok_or_else(|| "summary snapshot zstd frame missing content size".to_string())?;
        let declared = usize::try_from(declared)
            .map_err(|_| "summary snapshot content size overflows usize".to_string())?;
        if !(16..=MAX_SUMMARY_SNAPSHOT_BYTES).contains(&declared) {
            return Err(format!(
                "summary snapshot content size {declared} is out of valid bounds"
            ));
        }
        let mut decompressor = zstd::bulk::Decompressor::new()
            .map_err(|err| format!("zstd decompressor init failed: {err}"))?;
        let mut raw = decompressor
            .decompress(compressed, declared)
            .map_err(|err| format!("zstd summary snapshot decompress failed: {err}"))?;
        if raw.len() != declared || raw.len() < 16 {
            return Err(format!(
                "summary snapshot decompressed to {} bytes, expected {declared}",
                raw.len()
            ));
        }
        if raw[0..4] != SUMMARY_SNAPSHOT_MAGIC {
            return Err("invalid summary snapshot magic".to_string());
        }
        let version = u32::from_le_bytes(raw[4..8].try_into().unwrap());
        if version != SUMMARY_SNAPSHOT_FORMAT_VERSION {
            return Err(format!("unsupported summary snapshot version {version}"));
        }
        let prev_gen = u32::from_le_bytes(raw[8..12].try_into().unwrap());
        if prev_gen != expected_prev_gen {
            return Err(format!(
                "summary snapshot generation {prev_gen} != expected {expected_prev_gen}"
            ));
        }
        let sites_per_key = u32::from_le_bytes(raw[12..16].try_into().unwrap());
        if sites_per_key as usize != SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
            return Err(format!(
                "summary snapshot sites_per_key {sites_per_key} != expected {SUMMARY_UNATTRIBUTED_SITES_PER_KEY}"
            ));
        }

        raw[8..12].copy_from_slice(&new_gen.to_le_bytes());

        let mut compressor = zstd::bulk::Compressor::new(crate::payload_codec::SNAPSHOT_ZSTD_LEVEL)
            .map_err(|err| format!("zstd compressor init failed: {err}"))?;
        compressor
            .include_checksum(true)
            .map_err(|err| format!("zstd checksum enable failed: {err}"))?;
        compressor
            .compress(&raw)
            .map_err(|err| format!("zstd summary snapshot recompress failed: {err}"))
    }

    /// Decode and strictly validate a binary snapshot blob produced by
    /// [`Self::encode_snapshot`].
    pub fn decode_snapshot(compressed: &[u8], expected_generation: u32) -> Result<Self, String> {
        let declared = zstd::zstd_safe::get_frame_content_size(compressed)
            .map_err(|_| "corrupt zstd frame header in summary snapshot".to_string())?
            .ok_or_else(|| "summary snapshot zstd frame missing content size".to_string())?;
        let declared = usize::try_from(declared)
            .map_err(|_| "summary snapshot content size overflows usize".to_string())?;
        if declared > MAX_SUMMARY_SNAPSHOT_BYTES {
            return Err(format!(
                "summary snapshot content size {declared} exceeds {MAX_SUMMARY_SNAPSHOT_BYTES}-byte limit"
            ));
        }
        let mut decompressor = zstd::bulk::Decompressor::new()
            .map_err(|err| format!("zstd decompressor init failed: {err}"))?;
        let raw = decompressor
            .decompress(compressed, declared)
            .map_err(|err| format!("zstd summary snapshot decompress failed: {err}"))?;

        let mut cur = Reader::new(&raw);
        let magic = cur.read_bytes(4)?;
        if magic != SUMMARY_SNAPSHOT_MAGIC {
            return Err("invalid summary snapshot magic".to_string());
        }
        let version = cur.read_u32()?;
        if version != SUMMARY_SNAPSHOT_FORMAT_VERSION {
            return Err(format!("unsupported summary snapshot version {version}"));
        }
        let generation_id = cur.read_u32()?;
        if generation_id != expected_generation {
            return Err(format!(
                "summary snapshot generation {generation_id} != expected {expected_generation}"
            ));
        }
        let sites_per_key = cur.read_u32()?;
        if sites_per_key as usize != SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
            return Err(format!(
                "summary snapshot sites_per_key {sites_per_key} != expected {SUMMARY_UNATTRIBUTED_SITES_PER_KEY}"
            ));
        }

        let files = cur.read_sorted_string_table("files")?;
        let languages = cur.read_string_table("languages")?;
        let symbol_names = cur.read_sorted_string_table("symbol_names")?;
        let callee_names = cur.read_sorted_string_table("callee_names")?;
        let source_symbols = cur.read_sorted_string_table("source_symbols")?;

        if files.len() > ID_MASK as usize {
            return Err("files table exceeds 31-bit index limit".to_string());
        }
        if callee_names.len() > ID_MASK as usize {
            return Err("callee_names table exceeds 31-bit index limit".to_string());
        }

        // Live file metadata.
        let live_count = cur.read_u32()? as usize;
        if live_count > files.len() {
            return Err("live_files count exceeds files table length".to_string());
        }
        let mut live_files = Vec::with_capacity(live_count);
        let mut prev_file_id: Option<u32> = None;
        for _ in 0..live_count {
            let file_id = cur.read_u32()?;
            let language_id = cur.read_u16()?;
            let display_language_id = cur.read_u16()?;
            let flags = cur.read_u8()?;
            if file_id as usize >= files.len() {
                return Err("live_files file_id out of bounds".to_string());
            }
            if let Some(prev) = prev_file_id {
                if file_id <= prev {
                    return Err("live_files not strictly sorted by file_id".to_string());
                }
            }
            prev_file_id = Some(file_id);
            if usize::from(language_id) >= languages.len()
                || usize::from(display_language_id) >= languages.len()
            {
                return Err("live_files language_id out of bounds".to_string());
            }
            live_files.push(FileMetaEntry {
                file_id,
                language_id,
                display_language_id,
                flags,
            });
        }

        // `by_callee`
        let by_callee_offsets = cur.read_u32_vec()?;
        let by_callee_truncated = cur.read_len_prefixed_bytes()?;
        let by_callee_sites = cur.read_u32_vec()?;
        validate_csr(
            "by_callee",
            callee_names.len(),
            &by_callee_offsets,
            &by_callee_truncated,
            by_callee_sites.len(),
        )?;
        for &packed in &by_callee_sites {
            if ((packed & ID_MASK) as usize) >= files.len() {
                return Err("by_callee file_id out of bounds".to_string());
            }
        }

        // `by_source_symbol`
        let by_source_symbol_offsets = cur.read_u32_vec()?;
        let by_source_symbol_truncated = cur.read_len_prefixed_bytes()?;
        let sym_site_count = cur.read_u32()? as usize;
        let mut by_source_symbol_sites = Vec::with_capacity(sym_site_count.min(1 << 20));
        for _ in 0..sym_site_count {
            let packed_file = cur.read_u32()?;
            let callee_id = cur.read_u32()?;
            if ((packed_file & ID_MASK) as usize) >= files.len() {
                return Err("by_source_symbol file_id out of bounds".to_string());
            }
            if (callee_id as usize) >= callee_names.len() {
                return Err("by_source_symbol callee_id out of bounds".to_string());
            }
            by_source_symbol_sites.push((packed_file, callee_id));
        }
        validate_csr(
            "by_source_symbol",
            source_symbols.len(),
            &by_source_symbol_offsets,
            &by_source_symbol_truncated,
            by_source_symbol_sites.len(),
        )?;

        // `by_source_file`
        let by_source_file_offsets = cur.read_u32_vec()?;
        let by_source_file_truncated = cur.read_len_prefixed_bytes()?;
        let by_source_file_sites = cur.read_u32_vec()?;
        validate_csr(
            "by_source_file",
            files.len(),
            &by_source_file_offsets,
            &by_source_file_truncated,
            by_source_file_sites.len(),
        )?;
        for &packed in &by_source_file_sites {
            if ((packed & ID_MASK) as usize) >= callee_names.len() {
                return Err("by_source_file callee_id out of bounds".to_string());
            }
        }

        if !cur.is_empty() {
            return Err("trailing bytes in summary snapshot".to_string());
        }

        Ok(Self {
            generation_id,
            files,
            languages,
            symbol_names,
            callee_names,
            source_symbols,
            live_files,
            by_callee_offsets,
            by_callee_truncated,
            by_callee_sites,
            by_source_symbol_offsets,
            by_source_symbol_truncated,
            by_source_symbol_sites,
            by_source_file_offsets,
            by_source_file_truncated,
            by_source_file_sites,
        })
    }
}

fn validate_csr(
    label: &str,
    key_count: usize,
    offsets: &[u32],
    truncated_bits: &[u8],
    sites_len: usize,
) -> Result<(), String> {
    if offsets.len() != key_count + 1 {
        return Err(format!("{label} offsets length mismatch"));
    }
    if truncated_bits.len() != key_count.div_ceil(8) {
        return Err(format!("{label} truncated bitset length mismatch"));
    }
    if offsets.first().copied() != Some(0) {
        return Err(format!("{label} offsets must start at 0"));
    }
    for window in offsets.windows(2) {
        if window[1] < window[0] {
            return Err(format!("{label} offsets not monotonic"));
        }
    }
    if offsets.last().copied().map(|v| v as usize) != Some(sites_len) {
        return Err(format!("{label} final offset does not match sites length"));
    }
    Ok(())
}

fn write_string_table(out: &mut Vec<u8>, items: &[String]) -> Result<(), String> {
    let count = u32::try_from(items.len())
        .map_err(|_| "string table count exceeds u32::MAX".to_string())?;
    out.extend_from_slice(&count.to_le_bytes());
    for s in items {
        let len =
            u32::try_from(s.len()).map_err(|_| "string length exceeds u32::MAX".to_string())?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    Ok(())
}

fn write_u32_vec(out: &mut Vec<u8>, items: &[u32]) -> Result<(), String> {
    let count =
        u32::try_from(items.len()).map_err(|_| "u32 slice length exceeds u32::MAX".to_string())?;
    out.extend_from_slice(&count.to_le_bytes());
    for &v in items {
        out.extend_from_slice(&v.to_le_bytes());
    }
    Ok(())
}

fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), String> {
    let len =
        u32::try_from(bytes.len()).map_err(|_| "byte slice length exceeds u32::MAX".to_string())?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos == self.buf.len()
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "snapshot cursor overflow".to_string())?;
        if end > self.buf.len() {
            return Err("unexpected EOF in summary snapshot".to_string());
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_len_prefixed_bytes(&mut self) -> Result<Vec<u8>, String> {
        let len = self.read_u32()? as usize;
        Ok(self.read_bytes(len)?.to_vec())
    }

    fn read_u32_vec(&mut self) -> Result<Vec<u32>, String> {
        let count = self.read_u32()? as usize;
        let byte_len = count
            .checked_mul(4)
            .ok_or_else(|| "u32 vec byte length overflow".to_string())?;
        let raw = self.read_bytes(byte_len)?;
        let mut out = Vec::with_capacity(count);
        for chunk in raw.as_chunks::<4>().0 {
            out.push(u32::from_le_bytes(*chunk));
        }
        Ok(out)
    }

    fn read_string_table(&mut self, label: &str) -> Result<Vec<String>, String> {
        let count = self.read_u32()? as usize;
        let mut out = Vec::with_capacity(count.min(1 << 20));
        for _ in 0..count {
            let len = self.read_u32()? as usize;
            let bytes = self.read_bytes(len)?;
            let s = std::str::from_utf8(bytes)
                .map_err(|_| format!("invalid UTF-8 in summary snapshot {label}"))?;
            out.push(s.to_string());
        }
        Ok(out)
    }

    fn read_sorted_string_table(&mut self, label: &str) -> Result<Vec<String>, String> {
        let items = self.read_string_table(label)?;
        for window in items.windows(2) {
            if window[1] <= window[0] {
                return Err(format!(
                    "summary snapshot {label} table is not strictly sorted"
                ));
            }
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_queries_match_expected() {
        let live_files = vec![
            SummaryFileInput {
                path: "src/b.rs".to_string(),
                language: "rust".to_string(),
                display_language: "rust".to_string(),
                is_clean: true,
                is_call_blind: false,
            },
            SummaryFileInput {
                path: "src/a.tf".to_string(),
                language: "hcl".to_string(),
                display_language: "hcl".to_string(),
                is_clean: false,
                is_call_blind: true,
            },
            SummaryFileInput {
                path: "src/hdr.h".to_string(),
                language: "c".to_string(),
                display_language: "cpp".to_string(),
                is_clean: true,
                is_call_blind: false,
            },
        ];
        let symbols: BTreeSet<String> = ["target_fn", "other_fn"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let unresolved = vec![
            // Explained -> skipped
            SummaryUnresolvedInput {
                source_file: "src/b.rs",
                source_symbol: "src/b.rs::caller",
                callee_name: "target_fn",
                receiver: None,
                is_explained: true,
            },
            // Receiver with no namesake -> skipped
            SummaryUnresolvedInput {
                source_file: "src/b.rs",
                source_symbol: "src/b.rs::caller",
                callee_name: "missing_fn",
                receiver: Some("obj"),
                is_explained: false,
            },
            // Receiver-less without namesake -> kept
            SummaryUnresolvedInput {
                source_file: "src/b.rs",
                source_symbol: "src/b.rs::caller",
                callee_name: "free_fn",
                receiver: None,
                is_explained: false,
            },
            // 5 unattributed sites for `target_fn` -> truncated at 4
            SummaryUnresolvedInput {
                source_file: "src/z.rs",
                source_symbol: "src/z.rs::f5",
                callee_name: "target_fn",
                receiver: Some("crate::mod"),
                is_explained: false,
            },
            SummaryUnresolvedInput {
                source_file: "src/a.rs",
                source_symbol: "src/a.rs::f1",
                callee_name: "target_fn",
                receiver: Some("x"),
                is_explained: false,
            },
            SummaryUnresolvedInput {
                source_file: "src/b.rs",
                source_symbol: "src/b.rs::f2",
                callee_name: "target_fn",
                receiver: Some("crate::path"),
                is_explained: false,
            },
            SummaryUnresolvedInput {
                source_file: "src/c.rs",
                source_symbol: "src/c.rs::f3",
                callee_name: "target_fn",
                receiver: None,
                is_explained: false,
            },
            SummaryUnresolvedInput {
                source_file: "src/d.rs",
                source_symbol: "src/d.rs::f4",
                callee_name: "target_fn",
                receiver: Some("y"),
                is_explained: false,
            },
        ];

        let built = GenerationSummarySnapshot::build(7, &live_files, symbols, &unresolved).unwrap();
        let blob = built.encode_snapshot().unwrap();
        let decoded = GenerationSummarySnapshot::decode_snapshot(&blob, 7).unwrap();
        assert_eq!(built, decoded);

        assert!(decoded.contains_symbol_name("target_fn"));
        assert!(!decoded.contains_symbol_name("missing_fn"));

        let h_meta = decoded.file_meta("src/hdr.h").unwrap();
        assert_eq!(h_meta.language, "c");
        assert_eq!(h_meta.display_language, "cpp");
        assert!(h_meta.is_clean);
        assert!(!h_meta.is_call_blind);

        let tf_meta = decoded.file_meta("src/a.tf").unwrap();
        assert!(tf_meta.is_call_blind);
        assert!(!tf_meta.is_clean);
        assert!(decoded.file_meta("src/z.rs").is_none());

        let (callee_sites, truncated) = decoded.unattributed_by_callee("target_fn");
        assert!(truncated);
        assert_eq!(callee_sites.len(), SUMMARY_UNATTRIBUTED_SITES_PER_KEY);
        assert_eq!(callee_sites[0].source_file, "src/a.rs");
        assert!(!callee_sites[0].receiver_is_qualified_path);
        assert_eq!(callee_sites[1].source_file, "src/b.rs");
        assert!(callee_sites[1].receiver_is_qualified_path);
        assert_eq!(callee_sites[2].source_file, "src/c.rs");
        assert_eq!(callee_sites[3].source_file, "src/d.rs");

        // Wrong generation rejected.
        assert!(GenerationSummarySnapshot::decode_snapshot(&blob, 8).is_err());
        // Corrupt bytes rejected.
        let mut corrupt = blob.clone();
        *corrupt.last_mut().unwrap() ^= 0xFF;
        assert!(GenerationSummarySnapshot::decode_snapshot(&corrupt, 7).is_err());

        // Header-only generation patch matches a fresh encode for generation 8.
        let patched_blob = GenerationSummarySnapshot::patch_snapshot_header_generation(&blob, 7, 8)
            .expect("header patch");
        let rebuilt_gen8 = GenerationSummarySnapshot::build(
            8,
            &live_files,
            ["target_fn", "other_fn"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            &unresolved,
        )
        .unwrap()
        .encode_snapshot()
        .unwrap();
        assert_eq!(patched_blob, rebuilt_gen8);
        assert!(GenerationSummarySnapshot::patch_snapshot_header_generation(&blob, 99, 8).is_err());
    }
}
