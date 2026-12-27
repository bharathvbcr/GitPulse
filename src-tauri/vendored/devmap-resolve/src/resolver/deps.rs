//! Thread-local dependency tracking and deterministic per-bucket fingerprinting
//! for per-file resolution reuse.
//!
//! During [`Resolver::resolve_pass`], each file's resolution runs inside a
//! [`DepRecordGuard`] on its own rayon worker thread (zero lock contention).
//! Every lookup on a [`TrackedMap`], [`TrackedSet`], [`TrackedVec`], or
//! [`TrackedValue`] records the queried bucket ID into the active thread-local
//! recorder — including misses, so a key that is later added invalidates any
//! file that previously observed its absence.
//!
//! After [`Resolver::index_extractions`] finishes populating all tables,
//! [`Resolver::refresh_bucket_fingerprints`] computes a deterministic 64-bit
//! fingerprint for every populated bucket (and whole-table bucket). Absent
//! buckets have fingerprint [`ABSENT_FINGERPRINT`] (`0`), and populated
//! buckets are guaranteed non-zero.

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::ops::RangeBounds;
use std::sync::Arc;

use devmap_extract::model::SymbolKind;
use serde::{Deserialize, Serialize};

use crate::model::LangFamily;

/// Fingerprint reserved for a queried bucket that is absent from the index.
pub(super) const ABSENT_FINGERPRINT: u64 = 0;

/// Fingerprint for a present entry in a [`TrackedSet`].
const PRESENT_FINGERPRINT: u64 = 1;

/// Deterministic 64-bit hasher (FNV-1a with SplitMix64 avalanche finalizer).
///
/// Unlike `std::collections::hash_map::DefaultHasher`, this produces identical
/// outputs across processes, architectures, and Rust releases.
pub(super) struct DetHasher {
    state: u64,
}

impl Default for DetHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl DetHasher {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    pub(super) const fn new() -> Self {
        Self {
            state: Self::OFFSET_BASIS,
        }
    }

    pub(super) fn finish_non_zero(&self) -> u64 {
        non_zero(self.finish())
    }
}

impl Hasher for DetHasher {
    fn finish(&self) -> u64 {
        splitmix64(self.state)
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.state;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(Self::PRIME);
        }
        self.state = h;
    }
}

impl fmt::Write for DetHasher {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_usize(s.len());
        self.write(s.as_bytes());
        Ok(())
    }
}

#[inline]
pub(super) const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
pub(super) const fn non_zero(h: u64) -> u64 {
    if h == ABSENT_FINGERPRINT {
        1
    } else {
        h
    }
}

/// Fast identity hasher for pre-hashed `u64` bucket IDs.
#[derive(Default)]
pub(super) struct IdentityHasher(u64);

impl Hasher for IdentityHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

pub(super) type BucketSet = HashSet<u64, BuildHasherDefault<IdentityHasher>>;
pub(super) type BucketMap = HashMap<u64, u64, BuildHasherDefault<IdentityHasher>>;

thread_local! {
    static RECORDER_STACK: RefCell<Vec<BucketSet>> = const { RefCell::new(Vec::new()) };
}

/// RAII guard that pushes a fresh thread-local dependency bucket set onto the
/// current thread's recorder stack and pops it on drop.
pub(super) struct DepRecordGuard {
    active: bool,
}

impl DepRecordGuard {
    pub(super) fn push() -> Self {
        RECORDER_STACK.with(|stack| {
            stack.borrow_mut().push(BucketSet::default());
        });
        Self { active: true }
    }

    /// Pop the active frame, propagate its recorded buckets into any enclosing
    /// frame on the same thread, and return the sorted, deduplicated bucket IDs
    /// recorded since [`Self::push`].
    pub(super) fn finish_sorted(mut self) -> Vec<u64> {
        self.active = false;
        let set = RECORDER_STACK.with(|stack| {
            let mut stack = stack.borrow_mut();
            let popped = stack.pop().unwrap_or_default();
            if let Some(parent) = stack.last_mut() {
                parent.extend(popped.iter().copied());
            }
            popped
        });
        let mut ids: Vec<u64> = set.into_iter().collect();
        ids.sort_unstable();
        ids
    }
}

impl Drop for DepRecordGuard {
    fn drop(&mut self) {
        if self.active {
            RECORDER_STACK.with(|stack| {
                let _ = stack.borrow_mut().pop();
            });
        }
    }
}

/// Record a single bucket ID into the active thread-local recorder, if any.
#[inline]
pub(super) fn record_bucket(id: u64) {
    RECORDER_STACK.with(|stack| {
        if let Some(top) = stack.borrow_mut().last_mut() {
            top.insert(id);
        }
    });
}

/// Replay a slice of previously captured bucket IDs into the active
/// thread-local recorder (used on shared cache hits).
#[inline]
pub(super) fn record_buckets(ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    RECORDER_STACK.with(|stack| {
        if let Some(top) = stack.borrow_mut().last_mut() {
            top.extend(ids.iter().copied());
        }
    });
}

/// Unique identifier for every tracked index table in [`super::Resolver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u16)]
pub(super) enum TableId {
    SymbolIndex = 1,
    FileSymbols = 2,
    SelectorSymbols = 3,
    EntryNames = 4,
    FilesByDir = 5,
    PyFilesByName = 6,
    PathModuleBindings = 7,
    PySearchDirs = 8,
    RustCrateRoots = 9,
    RustManifestCrates = 10,
    RustDeclaredRoots = 11,
    RustDeclaredLibs = 12,
    PythonManifestRoots = 13,
    PyPackageParents = 14,
    SwiftTargets = 15,
    RustSignatures = 16,
    UnexportedSymbols = 17,
    ReexportChains = 18,
    ReexportGlobCutoff = 19,
    RustRestrictedReexports = 20,
    RustRestrictedModuleGlobs = 21,
    RustGlobCollisions = 22,
    RustRestrictedClaims = 23,
    RustDemotedChains = 24,
    RustModuleGlobs = 25,
    RustOpaquePublishers = 26,
    RustCrateMacros = 27,
    RustCrateOfFile = 28,
    RustGlobNames = 29,
    RustScopeGlobs = 30,
    RustScopeNamed = 31,
    DefaultExports = 32,
    ReceiverTypes = 33,
    ScopedReceiverTypes = 34,
    PoisonedReceiverKeys = 35,
    TypeMethods = 36,
    Supertypes = 37,
    PythonBases = 38,
    PythonImportBinds = 39,
    PythonDecorated = 40,
    PythonClassEnclosers = 41,
    PythonDynamicAll = 42,
    PythonScopedImportBindings = 43,
    PythonAmbiguousScopedImports = 44,
    Subtypes = 45,
    ImportBindings = 46,
    CstyleIncludedFiles = 47,
    ValueImports = 48,
    ModuleValueTypes = 49,
    InertValues = 50,
    StarExportFiles = 51,
    ModuleValueMembers = 52,
    JsObjects = 53,
    ReturnTypes = 54,
    ModuleValueFactories = 55,
    DeclaredTypes = 56,
    ExternalImports = 57,
    UnindexedLocalImports = 58,
    ExternalModuleRoots = 59,
    LocalModuleRoots = 60,
    QualifiedNames = 61,
    SharedIdentities = 62,
    SymbolParents = 63,
    ScopeChildren = 64,
    GoModules = 65,
    TsProjects = 66,
    TsWorkspaces = 67,
    GoPackageByFile = 68,
    GoPackageSymbols = 69,
    GoPackageMethods = 70,
    GoPackageMemberVetoes = 71,
    GoPackageDirsUnvouched = 72,
    DeclarationLossScopes = 73,
    GoConstrainedFiles = 74,
    SwiftModuleByFile = 75,
    JvmPackageByFile = 76,
    SwiftTypeAliases = 77,
    SwiftUnassignedTypeMentions = 78,
    SwiftTypeHeaderMentions = 79,
    JvmPackageSymbols = 80,
    JvmUnsurePackages = 81,
    JvmTables = 82,
    FieldInitializers = 83,
    GradleModuleDirs = 84,
    SwiftModuleFiles = 85,
    SwiftModuleSymbols = 86,
    ScopeLocals = 87,
    RustInlineModules = 88,
    RustSiteScope = 89,
    RustImportTargets = 90,
    RustCfgBodies = 91,
    RustInterimFiles = 92,
    RustMethodImpls = 93,
    RustImplRowFiles = 94,
    RustAliasedNames = 95,
    UppercaseLocalNames = 96,
    RustDerefTargets = 97,
    RustBlanketMethods = 98,
    MaxIndexedPathDepth = 99,
    UniqueBasename = 100,
    // Sub-index tables
    GoModelPkgs = 101,
    GoModelImports = 102,
    GoModelDotImporters = 103,
    GoModelIncompleteDirs = 104,
    RustModuleGraphInstances = 105,
    RustModuleGraphCrateIdByRoot = 106,
    RustModuleGraphCrateModuleMap = 107,
    RustModuleGraphInlineModuleMap = 108,
    RustModuleGraphCrateSetOf = 109,
    CppKnownNamespaces = 110,
    CppInlineNamespaces = 111,
    CppNsSymbols = 112,
    CppAnonSymbols = 113,
    CppNsTypeMembers = 114,
    CppTypeNames = 115,
    CppTypeIdentities = 116,
    CSharpKnownNamespaces = 117,
    CSharpNsTypes = 118,
    CSharpTypeByFqn = 119,
    CSharpTypeMembers = 120,
    CSharpProjectGlobalUsings = 121,
    RustCrateDepRoots = 122,
    PyFactsExtracted = 123,
    PyLocalRebindings = 124,
    PyMultiBoundLocals = 125,
    PyCallableParams = 126,
    PyAttrAssigns = 127,
    PyTupleUnpacks = 128,
    PyReturnShapes = 129,
    PyFixtures = 130,
    PyFixtureFunctions = 131,
    PyParametrizedParams = 132,
    KotlinFnFacts = 133,
    KotlinBindingTypeArgs = 134,
    CSharpFileProjectRoot = 135,
    CSharpProjects = 136,
    RubyMixinIncluders = 137,
    ComposerManifests = 138,
    PhpKnownNamespaces = 139,
    PhpFqnSymbols = 140,
    PhpFqnTypes = 141,
    PhpFqnFunctions = 142,
    PhpTypeMembers = 143,
    TypeFields = 144,
    Contracts = 145,
    CppTemplateFnFacts = 146,
    CppBindingTypeArgs = 147,
    CSharpNamespaceFiles = 148,
    SvelteStoreBindings = 149,
    SvelteStoreTypes = 150,
    SvelteStoreTypesByName = 151,
    SvelteStoreFactories = 152,
    RustSliceImplTypes = 153,
    RustCargoExternalRoots = 154,
    RustDeclaredMethodNames = 155,
    RustLocalBindings = 156,
    StructuralTypes = 157,
    StructuralAliasesByName = 158,
    TsExportGraph = 159,
}

/// Bitmask bounding per-key dependency bucket IDs to a 28-bit space
/// (`268,435,456` buckets). Collisions are sound because a bucket's
/// fingerprint is the sum of its entries' terms ([`add_bucket_term`]): it
/// changes when any one of them does, and only then. Bounding the
/// bucket space to 28 bits cuts sorted delta-varint `deps_blob` storage from
/// ~43.1 MiB to ~14.8 MiB on large corpora with negligible false-positive
/// invalidation (~1 in 268M per bucket pair).
const KEY_BUCKET_MASK: u64 = (1u64 << 28) - 1;

/// Disjoint base for whole-table dependency bucket IDs so they never collide
/// with any 28-bit per-key [`bucket_id`].
const WHOLE_BUCKET_BASE: u64 = 1u64 << 28;

#[inline]
pub(super) fn bucket_id<K: Hash + ?Sized>(table: TableId, key: &K) -> u64 {
    let mut h = DetHasher::new();
    0x01u8.hash(&mut h);
    (table as u16).hash(&mut h);
    key.hash(&mut h);
    h.finish() & KEY_BUCKET_MASK
}

#[inline]
pub(super) fn whole_bucket_id(table: TableId) -> u64 {
    WHOLE_BUCKET_BASE | (table as u64)
}

/// Add `term` to the running sum held for `bucket`.
///
/// A bucket's fingerprint is the wrapping sum of what each of its entries
/// contributes, so of two keys that share a 28-bit bucket ID each can be taken
/// out and put back on its own. An update that knows one entry's old and new
/// contribution then arrives at the very sum a cold index computes, whatever
/// else lives in the bucket. A sum of zero is an empty bucket and is not
/// stored. The whole-table bucket is the same sum over every entry.
#[inline]
pub(super) fn add_bucket_term(out: &mut BucketMap, bucket: u64, term: u64) {
    if term == 0 {
        return;
    }
    let sum = out
        .get(&bucket)
        .copied()
        .unwrap_or(ABSENT_FINGERPRINT)
        .wrapping_add(term);
    if sum == ABSENT_FINGERPRINT {
        out.remove(&bucket);
    } else {
        out.insert(bucket, sum);
    }
}

/// Add `fp` to `bucket`'s fingerprint (see [`add_bucket_term`]).
#[inline]
pub(super) fn put_fingerprint(out: &mut BucketMap, bucket: u64, fp: u64) {
    add_bucket_term(out, bucket, non_zero(fp));
}

/// 64-bit identity of one entry, for what it contributes to a bucket and for
/// what a delta update notes about it before an edit.
#[inline]
fn entry_key_hash<K: Hash + ?Sized>(table: TableId, key: &K) -> u64 {
    let mut h = DetHasher::new();
    0x02u8.hash(&mut h);
    (table as u16).hash(&mut h);
    key.hash(&mut h);
    h.finish()
}

/// What the entry `key_hash` holding a value of fingerprint `value_fp`
/// contributes to its buckets.
#[inline]
const fn entry_term(key_hash: u64, value_fp: u64) -> u64 {
    if value_fp == ABSENT_FINGERPRINT {
        0
    } else {
        splitmix64(key_hash ^ splitmix64(value_fp))
    }
}

/// Add one present entry to its own bucket and to its table's.
pub(super) fn write_entry<K: Hash + ?Sized>(
    out: &mut BucketMap,
    table: TableId,
    key: &K,
    value_fp: u64,
) {
    let term = entry_term(entry_key_hash(table, key), value_fp);
    add_bucket_term(out, bucket_id(table, key), term);
    add_bucket_term(out, whole_bucket_id(table), term);
}

/// The value fingerprints entries held before an edit, by [`entry_key_hash`].
#[derive(Default)]
pub(super) struct NotedEntries(BucketMap);

impl NotedEntries {
    /// Record what `key` holds, unless something is on record already.
    fn note<K: Hash + ?Sized>(&mut self, table: TableId, key: &K, value_fp: impl FnOnce() -> u64) {
        self.0
            .entry(entry_key_hash(table, key))
            .or_insert_with(value_fp);
    }

    /// Move `key`'s buckets from the value noted for it to `new`
    /// ([`ABSENT_FINGERPRINT`] on either side for an absent key), and record
    /// them in `mutated` if they changed. Only this entry's own terms move, so
    /// a second key sharing the 28-bit bucket neither makes an unchanged key
    /// look edited nor has its contribution lost.
    fn refresh<K: Hash + ?Sized>(
        &self,
        table: TableId,
        key: &K,
        new: u64,
        fps: &mut BucketMap,
        mutated: &mut BucketSet,
    ) {
        let key_hash = entry_key_hash(table, key);
        let old = self.0.get(&key_hash).copied().unwrap_or(ABSENT_FINGERPRINT);
        if old == new {
            return;
        }
        let moved = entry_term(key_hash, new).wrapping_sub(entry_term(key_hash, old));
        for bucket in [bucket_id(table, key), whole_bucket_id(table)] {
            add_bucket_term(fps, bucket, moved);
            mutated.insert(bucket);
        }
    }
}

/// Deterministic content fingerprint for index values.
pub(super) trait Fingerprint {
    fn fingerprint(&self, h: &mut DetHasher);
}

pub(super) fn fingerprint_of<T: Fingerprint + ?Sized>(value: &T) -> u64 {
    let mut h = DetHasher::new();
    value.fingerprint(&mut h);
    h.finish_non_zero()
}

/// Fingerprint any `Debug` type whose representation is deterministic (no
/// `HashMap`/`HashSet` iteration inside its `Debug` impl).
pub(super) fn fingerprint_debug<T: fmt::Debug + ?Sized>(value: &T, h: &mut DetHasher) {
    let _ = write!(h, "{value:?}");
}

impl Fingerprint for str {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.len().hash(h);
        self.as_bytes().hash(h);
    }
}

impl Fingerprint for String {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.as_str().fingerprint(h);
    }
}

impl Fingerprint for &str {
    fn fingerprint(&self, h: &mut DetHasher) {
        (*self).fingerprint(h);
    }
}

impl Fingerprint for Arc<str> {
    fn fingerprint(&self, h: &mut DetHasher) {
        (**self).fingerprint(h);
    }
}

impl Fingerprint for bool {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.hash(h);
    }
}

impl Fingerprint for u8 {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.hash(h);
    }
}

impl Fingerprint for u32 {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.hash(h);
    }
}

impl Fingerprint for u64 {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.hash(h);
    }
}

impl Fingerprint for usize {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.hash(h);
    }
}

impl Fingerprint for SymbolKind {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.hash(h);
    }
}

impl Fingerprint for LangFamily {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.hash(h);
    }
}

impl<T: Fingerprint> Fingerprint for Option<T> {
    fn fingerprint(&self, h: &mut DetHasher) {
        match self {
            None => 0u8.hash(h),
            Some(v) => {
                1u8.hash(h);
                v.fingerprint(h);
            }
        }
    }
}

impl<A: Fingerprint, B: Fingerprint> Fingerprint for (A, B) {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.0.fingerprint(h);
        self.1.fingerprint(h);
    }
}

impl<A: Fingerprint, B: Fingerprint, C: Fingerprint> Fingerprint for (A, B, C) {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.0.fingerprint(h);
        self.1.fingerprint(h);
        self.2.fingerprint(h);
    }
}

impl<A: Fingerprint, B: Fingerprint, C: Fingerprint, D: Fingerprint> Fingerprint for (A, B, C, D) {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.0.fingerprint(h);
        self.1.fingerprint(h);
        self.2.fingerprint(h);
        self.3.fingerprint(h);
    }
}

impl<T: Fingerprint> Fingerprint for [T] {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.len().hash(h);
        for item in self {
            item.fingerprint(h);
        }
    }
}

impl<T: Fingerprint> Fingerprint for Vec<T> {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.as_slice().fingerprint(h);
    }
}

impl<T: Fingerprint> Fingerprint for BTreeSet<T> {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.len().hash(h);
        for item in self {
            item.fingerprint(h);
        }
    }
}

impl<K: Fingerprint, V: Fingerprint> Fingerprint for BTreeMap<K, V> {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.len().hash(h);
        for (k, v) in self {
            k.fingerprint(h);
            v.fingerprint(h);
        }
    }
}

/// A `BTreeMap` whose reads are recorded into the active thread-local
/// [`DepRecordGuard`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TrackedMap<K: Ord, V> {
    table: TableId,
    inner: BTreeMap<K, V>,
}

impl<K: Ord, V> TrackedMap<K, V> {
    pub(super) fn new(table: TableId) -> Self {
        Self {
            table,
            inner: BTreeMap::new(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.inner.clear();
    }

    pub(super) fn replace(&mut self, map: BTreeMap<K, V>) {
        self.inner = map;
    }

    pub(super) fn as_untracked(&self) -> &BTreeMap<K, V> {
        &self.inner
    }

    pub(super) fn as_mut_untracked(&mut self) -> &mut BTreeMap<K, V> {
        &mut self.inner
    }

    pub(super) fn len(&self) -> usize {
        record_bucket(whole_bucket_id(self.table));
        self.inner.len()
    }

    pub(super) fn values_mut(&mut self) -> std::collections::btree_map::ValuesMut<'_, K, V> {
        self.inner.values_mut()
    }

    pub(super) fn iter(&self) -> std::collections::btree_map::Iter<'_, K, V> {
        record_bucket(whole_bucket_id(self.table));
        self.inner.iter()
    }

    pub(super) fn keys(&self) -> std::collections::btree_map::Keys<'_, K, V> {
        record_bucket(whole_bucket_id(self.table));
        self.inner.keys()
    }

    pub(super) fn is_empty(&self) -> bool {
        record_bucket(whole_bucket_id(self.table));
        self.inner.is_empty()
    }
}

impl<K: Ord, V> TrackedMap<K, V> {
    pub(super) fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.inner.insert(key, value)
    }

    pub(super) fn entry(&mut self, key: K) -> std::collections::btree_map::Entry<'_, K, V> {
        self.inner.entry(key)
    }

    pub(super) fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.inner.remove(key)
    }

    pub(super) fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Ord + Hash + ?Sized,
    {
        record_bucket(bucket_id(self.table, key));
        self.inner.get(key)
    }

    pub(super) fn get_key_value<Q>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
        Q: Ord + Hash + ?Sized,
    {
        record_bucket(bucket_id(self.table, key));
        self.inner.get_key_value(key)
    }

    pub(super) fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Ord + Hash + ?Sized,
    {
        record_bucket(bucket_id(self.table, key));
        self.inner.contains_key(key)
    }

    pub(super) fn range<T, R>(&self, range: R) -> std::collections::btree_map::Range<'_, K, V>
    where
        T: Ord + ?Sized,
        K: Borrow<T>,
        R: RangeBounds<T>,
    {
        record_bucket(whole_bucket_id(self.table));
        self.inner.range(range)
    }
}

impl<K: Ord + Hash, V: Fingerprint> TrackedMap<K, V> {
    pub(super) fn write_fingerprints(&self, out: &mut BucketMap) {
        for (k, v) in &self.inner {
            write_entry(out, self.table, k, fingerprint_of(v));
        }
    }

    fn value_fingerprint<Q>(&self, key: &Q) -> u64
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.inner
            .get(key)
            .map_or(ABSENT_FINGERPRINT, fingerprint_of)
    }

    /// Record what `key` holds now, unless it is on record already: the value
    /// [`Self::refresh_key_fingerprint`] takes out of the key's buckets once
    /// the table has been edited. Call it before the edit for every key the
    /// edit may change or remove, and for one it may add to a table where
    /// another file can hold that key.
    pub(super) fn note_fingerprint<Q>(&self, key: &Q, before: &mut NotedEntries)
    where
        K: Borrow<Q>,
        Q: Ord + Hash + ?Sized,
    {
        before.note(self.table, key, || self.value_fingerprint(key));
    }

    /// Move `key`'s bucket and the table's from what `before` noted to what
    /// the table holds now, and record them if they changed. A key with
    /// nothing noted was absent before the edit.
    pub(super) fn refresh_key_fingerprint(
        &self,
        key: &K,
        before: &NotedEntries,
        fps: &mut BucketMap,
        mutated: &mut BucketSet,
    ) {
        before.refresh(self.table, key, self.value_fingerprint(key), fps, mutated);
    }
}

impl<K: Ord, V> Extend<(K, V)> for TrackedMap<K, V> {
    fn extend<T: IntoIterator<Item = (K, V)>>(&mut self, iter: T) {
        self.inner.extend(iter);
    }
}

/// A `BTreeSet` whose reads are recorded into the active thread-local
/// [`DepRecordGuard`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TrackedSet<K: Ord> {
    table: TableId,
    inner: BTreeSet<K>,
}

impl<K: Ord> TrackedSet<K> {
    pub(super) fn new(table: TableId) -> Self {
        Self {
            table,
            inner: BTreeSet::new(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.inner.clear();
    }

    pub(super) fn replace(&mut self, set: BTreeSet<K>) {
        self.inner = set;
    }

    pub(super) fn as_untracked(&self) -> &BTreeSet<K> {
        &self.inner
    }

    pub(super) fn remove<Q>(&mut self, value: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.inner.remove(value)
    }

    pub(super) fn is_empty(&self) -> bool {
        record_bucket(whole_bucket_id(self.table));
        self.inner.is_empty()
    }
}

impl<K: Ord> TrackedSet<K> {
    pub(super) fn insert(&mut self, value: K) -> bool {
        self.inner.insert(value)
    }

    pub(super) fn contains<Q>(&self, value: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Ord + Hash + ?Sized,
    {
        record_bucket(bucket_id(self.table, value));
        self.inner.contains(value)
    }

    pub(super) fn range<T, R>(&self, range: R) -> std::collections::btree_set::Range<'_, K>
    where
        T: Ord + ?Sized,
        K: Borrow<T>,
        R: RangeBounds<T>,
    {
        record_bucket(whole_bucket_id(self.table));
        self.inner.range(range)
    }
}

impl<K: Ord + Hash> TrackedSet<K> {
    pub(super) fn write_fingerprints(&self, out: &mut BucketMap) {
        for k in &self.inner {
            write_entry(out, self.table, k, PRESENT_FINGERPRINT);
        }
    }

    fn value_fingerprint<Q>(&self, key: &Q) -> u64
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        if self.inner.contains(key) {
            PRESENT_FINGERPRINT
        } else {
            ABSENT_FINGERPRINT
        }
    }

    /// The set's [`TrackedMap::note_fingerprint`].
    pub(super) fn note_fingerprint<Q>(&self, key: &Q, before: &mut NotedEntries)
    where
        K: Borrow<Q>,
        Q: Ord + Hash + ?Sized,
    {
        before.note(self.table, key, || self.value_fingerprint(key));
    }

    /// The set's [`TrackedMap::refresh_key_fingerprint`].
    pub(super) fn refresh_key_fingerprint(
        &self,
        key: &K,
        before: &NotedEntries,
        fps: &mut BucketMap,
        mutated: &mut BucketSet,
    ) {
        before.refresh(self.table, key, self.value_fingerprint(key), fps, mutated);
    }
}

impl<K: Ord> Extend<K> for TrackedSet<K> {
    fn extend<T: IntoIterator<Item = K>>(&mut self, iter: T) {
        self.inner.extend(iter);
    }
}

/// A `Vec` whose reads record its whole-table bucket (for small manifest and
/// configuration tables).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TrackedVec<T> {
    table: TableId,
    inner: Vec<T>,
}

impl<T> TrackedVec<T> {
    pub(super) fn new(table: TableId) -> Self {
        Self {
            table,
            inner: Vec::new(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.inner.clear();
    }

    pub(super) fn replace(&mut self, values: Vec<T>) {
        self.inner = values;
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, T> {
        record_bucket(whole_bucket_id(self.table));
        self.inner.iter()
    }

    pub(super) fn as_slice(&self) -> &[T] {
        record_bucket(whole_bucket_id(self.table));
        &self.inner
    }
}

impl<T> std::ops::Deref for TrackedVec<T> {
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<'a, T> IntoIterator for &'a TrackedVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T: fmt::Debug> TrackedVec<T> {
    pub(super) fn write_debug_fingerprint(&self, out: &mut BucketMap) {
        let mut h = DetHasher::new();
        self.inner.len().hash(&mut h);
        for item in &self.inner {
            fingerprint_debug(item, &mut h);
        }
        put_fingerprint(out, whole_bucket_id(self.table), h.finish_non_zero());
    }
}

/// A scalar/optional index value whose reads record its whole-table bucket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TrackedValue<T> {
    table: TableId,
    inner: T,
}

impl<T> TrackedValue<T> {
    pub(super) fn new(table: TableId, inner: T) -> Self {
        Self { table, inner }
    }

    pub(super) fn set(&mut self, value: T) {
        self.inner = value;
    }

    pub(super) fn get(&self) -> &T {
        record_bucket(whole_bucket_id(self.table));
        &self.inner
    }
}

impl<T: fmt::Debug> TrackedValue<T> {
    pub(super) fn write_debug_fingerprint(&self, out: &mut BucketMap) {
        let mut h = DetHasher::new();
        fingerprint_debug(&self.inner, &mut h);
        put_fingerprint(out, whole_bucket_id(self.table), h.finish_non_zero());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracked_map_records_hits_and_misses_and_detects_changes() {
        let mut map = TrackedMap::new(TableId::SymbolIndex);
        map.insert("alpha".to_string(), vec!["a.rs".to_string()]);
        let mut fps_v1 = BucketMap::default();
        map.write_fingerprints(&mut fps_v1);

        let guard = DepRecordGuard::push();
        assert!(map.get("alpha").is_some());
        assert!(map.get("beta").is_none());
        let recorded = guard.finish_sorted();
        let deps: Vec<(u64, u64)> = recorded
            .iter()
            .map(|&bid| (bid, fps_v1.get(&bid).copied().unwrap_or(ABSENT_FINGERPRINT)))
            .collect();

        // Adding an unrelated key does not invalidate.
        map.insert("gamma".to_string(), vec!["g.rs".to_string()]);
        let mut fps_v2 = BucketMap::default();
        map.write_fingerprints(&mut fps_v2);
        assert!(deps.iter().all(|&(bid, fp)| fps_v2
            .get(&bid)
            .copied()
            .unwrap_or(ABSENT_FINGERPRINT)
            == fp));

        // Adding the previously-absent key "beta" DOES invalidate.
        map.insert("beta".to_string(), vec!["b.rs".to_string()]);
        let mut fps_v3 = BucketMap::default();
        map.write_fingerprints(&mut fps_v3);
        assert!(!deps.iter().all(|&(bid, fp)| fps_v3
            .get(&bid)
            .copied()
            .unwrap_or(ABSENT_FINGERPRINT)
            == fp));
    }

    #[test]
    fn nested_guard_captures_and_replays_cleanly() {
        let mut map = TrackedMap::new(TableId::ReexportChains);
        map.insert("a.ts::foo".to_string(), "b.ts".to_string());

        let outer = DepRecordGuard::push();
        let _ = map.get("x.ts::bar");
        let inner = DepRecordGuard::push();
        let _ = map.get("a.ts::foo");
        let inner_ids = inner.finish_sorted();
        record_buckets(&inner_ids);
        let outer_ids = outer.finish_sorted();

        assert_eq!(inner_ids.len(), 1);
        assert_eq!(outer_ids.len(), 2);
        assert!(outer_ids.contains(&bucket_id(TableId::ReexportChains, "a.ts::foo")));
        assert!(outer_ids.contains(&bucket_id(TableId::ReexportChains, "x.ts::bar")));
    }

    /// Two `declared_types`-shaped keys that share a 28-bit bucket.
    fn colliding_keys(table: TableId) -> (String, String) {
        let mut seen: HashMap<u64, String> = HashMap::new();
        for i in 0..2_000_000u32 {
            let key = format!("src/f{i}.rs:Owner:field{i}@type");
            if let Some(other) = seen.insert(bucket_id(table, &key), key.clone()) {
                return (other, key);
            }
        }
        panic!("no 28-bit bucket collision among two million keys");
    }

    fn cold_fingerprints(map: &TrackedMap<String, String>) -> BucketMap {
        let mut fps = BucketMap::default();
        map.write_fingerprints(&mut fps);
        fps
    }

    /// Editing, removing and re-adding one of two keys in a shared bucket
    /// leaves exactly the fingerprints a cold index of the result computes and
    /// reports the bucket as changed each time; putting the same value back
    /// reports nothing. The refresh used to compare the key's own fingerprint
    /// with the bucket's combined one, call the key edited, and so dirty the
    /// whole table; and removing the key dropped the other key's bucket.
    #[test]
    fn a_refreshed_key_in_a_shared_bucket_matches_a_cold_index() {
        let table = TableId::DeclaredTypes;
        let (left, right) = colliding_keys(table);
        let mut map = TrackedMap::new(table);
        map.insert(left.clone(), "Left".to_string());
        map.insert(right.clone(), "Right".to_string());
        map.insert("src/other.rs:T:x@type".to_string(), "X".to_string());
        let mut fps = cold_fingerprints(&map);

        for (value, moves) in [
            (Some("Left"), false),
            (Some("Edited"), true),
            (None, true),
            (None, false),
            (Some("Back"), true),
        ] {
            let mut before = NotedEntries::default();
            map.note_fingerprint(left.as_str(), &mut before);
            map.remove(left.as_str());
            if let Some(value) = value {
                map.insert(left.clone(), value.to_string());
            }
            let mut mutated = BucketSet::default();
            map.refresh_key_fingerprint(&left, &before, &mut fps, &mut mutated);
            let expected: BucketSet = if moves {
                [bucket_id(table, &left), whole_bucket_id(table)]
                    .into_iter()
                    .collect()
            } else {
                BucketSet::default()
            };
            assert_eq!(mutated, expected, "{value:?}");
            assert_eq!(fps, cold_fingerprints(&map), "{value:?}");
        }
    }
}
