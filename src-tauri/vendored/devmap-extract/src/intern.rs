//! Build-scoped string interner for corpus file paths and symbol/call strings.
//!
//! Stores all unique strings in contiguous UTF-8 arenas backed by a compact
//! open-addressing hash table (`Vec<u32>`), replacing millions of duplicated
//! heap-allocated `String`s across Stages 1–4 with 4-byte `Copy` handles
//! (`PathId`, `SymbolStrId`).
//!
//! Both handle types wrap [`std::num::NonZeroU32`] so `Option<PathId>` and
//! `Option<SymbolStrId>` remain 4 bytes via niche optimization.
//!
//! **Determinism contract**: Numeric handle values depend on insertion order
//! and MUST NEVER be used as ordering keys for persisted SQLite rows or
//! exported artifacts. Callers that sort interned records must compare resolved
//! `&str` slices via [`CorpusInterner::resolve_path`] / [`CorpusInterner::resolve_str`].

use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// 4-byte interned handle for a repository-relative file path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct PathId(NonZeroU32);

impl PathId {
    #[inline]
    pub fn from_index(index: u32) -> Self {
        let raw = index
            .checked_add(1)
            .expect("PathId index space exhausted (u32::MAX)");
        Self(NonZeroU32::new(raw).expect("index + 1 is always non-zero"))
    }

    #[inline]
    pub const fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0.get()
    }
}

/// 4-byte interned handle for a symbol name, qualified name, callee name,
/// receiver expression, detail string, or external module/environment label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct SymbolStrId(NonZeroU32);

impl SymbolStrId {
    #[inline]
    pub fn from_index(index: u32) -> Self {
        let raw = index
            .checked_add(1)
            .expect("SymbolStrId index space exhausted (u32::MAX)");
        Self(NonZeroU32::new(raw).expect("index + 1 is always non-zero"))
    }

    #[inline]
    pub const fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0.get()
    }
}

const EMPTY_SLOT: u32 = u32::MAX;

#[inline]
fn hash_str(s: &str) -> u64 {
    // 64-bit FNV-1a with avalanche mix: fast, deterministic, zero deps.
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51afd7ed558ccd);
    h ^= h >> 33;
    h
}

/// Contiguous UTF-8 string arena with O(1) interning and O(1) slice resolution.
#[derive(Debug, Clone)]
pub struct StringArena {
    /// Concatenated UTF-8 bytes of all interned strings.
    data: String,
    /// Byte offsets into `data`; string `i` lives at `offsets[i]..offsets[i + 1]`.
    /// Always has length `count + 1`, starting with `0`.
    offsets: Vec<u32>,
    /// Power-of-two open-addressing hash table storing 0-based string indices
    /// (or `EMPTY_SLOT`).
    buckets: Vec<u32>,
}

impl Default for StringArena {
    fn default() -> Self {
        Self::new()
    }
}

impl StringArena {
    pub fn new() -> Self {
        Self {
            data: String::new(),
            offsets: vec![0],
            buckets: Vec::new(),
        }
    }

    pub fn with_capacity(strings: usize, bytes: usize) -> Self {
        let bucket_cap = if strings == 0 {
            0
        } else {
            (strings.saturating_mul(2)).next_power_of_two().max(16)
        };
        Self {
            data: String::with_capacity(bytes),
            offsets: {
                let mut v = Vec::with_capacity(strings.saturating_add(1));
                v.push(0);
                v
            },
            buckets: vec![EMPTY_SLOT; bucket_cap],
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total heap bytes held by this arena's string buffer, offsets, and hash table.
    pub fn heap_bytes(&self) -> usize {
        self.data.capacity()
            + self.offsets.capacity() * std::mem::size_of::<u32>()
            + self.buckets.capacity() * std::mem::size_of::<u32>()
    }

    #[inline]
    pub fn get(&self, index: usize) -> &str {
        let start = self.offsets[index] as usize;
        let end = self.offsets[index + 1] as usize;
        &self.data[start..end]
    }

    #[inline]
    pub fn lookup(&self, s: &str) -> Option<u32> {
        if self.buckets.is_empty() {
            return None;
        }
        let mask = self.buckets.len() - 1;
        let mut slot = (hash_str(s) as usize) & mask;
        loop {
            let entry = self.buckets[slot];
            if entry == EMPTY_SLOT {
                return None;
            }
            if self.get(entry as usize) == s {
                return Some(entry);
            }
            slot = (slot + 1) & mask;
        }
    }

    pub fn intern(&mut self, s: &str) -> u32 {
        // Maintain <= 70% load factor.
        let count = self.len();
        if self.buckets.is_empty() || (count + 1) * 10 >= self.buckets.len() * 7 {
            let new_cap = (self.buckets.len().saturating_mul(2)).max(64);
            self.rehash(new_cap);
        }

        let mask = self.buckets.len() - 1;
        let mut slot = (hash_str(s) as usize) & mask;
        loop {
            let entry = self.buckets[slot];
            if entry == EMPTY_SLOT {
                let id = u32::try_from(count).expect("StringArena entry count overflowed u32");
                self.data.push_str(s);
                let end =
                    u32::try_from(self.data.len()).expect("StringArena byte length overflowed u32");
                self.offsets.push(end);
                self.buckets[slot] = id;
                return id;
            }
            if self.get(entry as usize) == s {
                return entry;
            }
            slot = (slot + 1) & mask;
        }
    }

    fn rehash(&mut self, new_cap: usize) {
        debug_assert!(new_cap.is_power_of_two());
        let mut new_buckets = vec![EMPTY_SLOT; new_cap];
        let mask = new_cap - 1;
        let count = self.len();
        for idx in 0..count {
            let s = self.get(idx);
            let mut slot = (hash_str(s) as usize) & mask;
            while new_buckets[slot] != EMPTY_SLOT {
                slot = (slot + 1) & mask;
            }
            new_buckets[slot] = idx as u32;
        }
        self.buckets = new_buckets;
    }
}

/// Build-scoped string interner shared across Stages 1–4.
///
/// Separates file paths (`PathId`) from symbol/callee/receiver strings
/// (`SymbolStrId`) for type safety and cache locality.
#[derive(Debug, Clone, Default)]
pub struct CorpusInterner {
    paths: StringArena,
    strings: StringArena,
}

impl CorpusInterner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(
        path_count: usize,
        path_bytes: usize,
        str_count: usize,
        str_bytes: usize,
    ) -> Self {
        Self {
            paths: StringArena::with_capacity(path_count, path_bytes),
            strings: StringArena::with_capacity(str_count, str_bytes),
        }
    }

    #[inline]
    pub fn intern_path(&mut self, path: &str) -> PathId {
        PathId::from_index(self.paths.intern(path))
    }

    #[inline]
    pub fn lookup_path(&self, path: &str) -> Option<PathId> {
        self.paths.lookup(path).map(PathId::from_index)
    }

    #[inline]
    pub fn resolve_path(&self, id: PathId) -> &str {
        self.paths.get(id.index())
    }

    #[inline]
    pub fn intern_str(&mut self, s: &str) -> SymbolStrId {
        SymbolStrId::from_index(self.strings.intern(s))
    }

    #[inline]
    pub fn lookup_str(&self, s: &str) -> Option<SymbolStrId> {
        self.strings.lookup(s).map(SymbolStrId::from_index)
    }

    #[inline]
    pub fn resolve_str(&self, id: SymbolStrId) -> &str {
        self.strings.get(id.index())
    }

    #[inline]
    pub fn intern_opt_str(&mut self, s: Option<&str>) -> Option<SymbolStrId> {
        s.map(|v| self.intern_str(v))
    }

    #[inline]
    pub fn resolve_opt_str(&self, id: Option<SymbolStrId>) -> Option<&str> {
        id.map(|v| self.resolve_str(v))
    }

    #[inline]
    pub fn path_count(&self) -> usize {
        self.paths.len()
    }

    #[inline]
    pub fn str_count(&self) -> usize {
        self.strings.len()
    }

    /// Total heap bytes held by both arenas.
    pub fn heap_bytes(&self) -> usize {
        self.paths.heap_bytes() + self.strings.heap_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_sizes_use_nonzero_niche_optimization() {
        assert_eq!(std::mem::size_of::<PathId>(), 4);
        assert_eq!(std::mem::size_of::<Option<PathId>>(), 4);
        assert_eq!(std::mem::size_of::<SymbolStrId>(), 4);
        assert_eq!(std::mem::size_of::<Option<SymbolStrId>>(), 4);
    }

    #[test]
    fn corpus_interner_deduplicates_paths_and_symbols() {
        let mut interner = CorpusInterner::new();
        let p1 = interner.intern_path("src/main.rs");
        let p2 = interner.intern_path("src/lib.rs");
        let p3 = interner.intern_path("src/main.rs");
        assert_eq!(p1, p3);
        assert_ne!(p1, p2);
        assert_eq!(interner.path_count(), 2);
        assert_eq!(interner.resolve_path(p1), "src/main.rs");
        assert_eq!(interner.resolve_path(p2), "src/lib.rs");
        assert_eq!(interner.lookup_path("src/lib.rs"), Some(p2));
        assert_eq!(interner.lookup_path("src/missing.rs"), None);

        let s1 = interner.intern_str("");
        let s2 = interner.intern_str("foo::bar");
        let s3 = interner.intern_str("नमस्ते::fn");
        assert_eq!(interner.intern_str(""), s1);
        assert_eq!(interner.resolve_str(s1), "");
        assert_eq!(interner.resolve_str(s2), "foo::bar");
        assert_eq!(interner.resolve_str(s3), "नमस्ते::fn");
        assert_eq!(interner.str_count(), 3);
    }

    #[test]
    fn string_arena_grows_and_rehashes_cleanly() {
        let mut arena = StringArena::new();
        let mut ids = Vec::with_capacity(2000);
        for i in 0..2000 {
            let s = format!("pkg/mod_{}/sym_{}", i % 37, i);
            ids.push((arena.intern(&s), s));
        }
        assert_eq!(arena.len(), 2000);
        for (id, expected) in &ids {
            assert_eq!(arena.get(*id as usize), expected.as_str());
            assert_eq!(arena.lookup(expected), Some(*id));
            assert_eq!(arena.intern(expected), *id);
        }
        assert_eq!(arena.len(), 2000);
    }
}
