//! Interned resolution graph types, [`ResolutionView`] abstraction, and
//! [`InterningResolutionChunkSink`].
//!
//! Replaces per-edge and per-unresolved-reference heap `String` clones with
//! 4-byte [`PathId`] and [`SymbolStrId`] handles backed by a single build-scoped
//! [`CorpusInterner`], and deduplicates repeated [`Arc<Resolution>`] allocations
//! via [`ResolutionPool`].
//!
//! **Determinism contract**: Sorting and deduplication compare resolved `&str`
//! slices (short-circuiting on handle equality for O(1) equal checks), so
//! numeric handle assignment order never affects emitted edge or ledger order.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use devmap_extract::intern::{CorpusInterner, PathId, SymbolStrId};
use devmap_extract::model::{Confidence, EdgeKind};
use rayon::prelude::*;

use crate::model::{
    AccessMode, Evidence, Resolution, ResolutionBudgetGap, ResolutionResult, ResolvedEdge,
    SiteBytes, UnresolvedClass, UnresolvedKind, UnresolvedReference,
};
use crate::resolver::{ChunkFileOutput, ResolutionChunkSink, StreamedResolutionSummary};

/// Compact 8-byte `Copy` representation of [`UnresolvedClass`] with
/// [`SymbolStrId`] handles instead of owned heap `String`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InternedUnresolvedClass {
    Builtin,
    HostGlobal { environment: SymbolStrId },
    LocalBinding,
    External { module: SymbolStrId },
    UninferredReceiver,
    UnresolvedMember,
    NoNamesake,
    ModulePath,
    Unresolved,
}

impl InternedUnresolvedClass {
    #[inline]
    pub fn from_owned(class: &UnresolvedClass, interner: &mut CorpusInterner) -> Self {
        match class {
            UnresolvedClass::Builtin => Self::Builtin,
            UnresolvedClass::HostGlobal { environment } => Self::HostGlobal {
                environment: interner.intern_str(environment),
            },
            UnresolvedClass::LocalBinding => Self::LocalBinding,
            UnresolvedClass::External { module } => Self::External {
                module: interner.intern_str(module),
            },
            UnresolvedClass::UninferredReceiver => Self::UninferredReceiver,
            UnresolvedClass::UnresolvedMember => Self::UnresolvedMember,
            UnresolvedClass::NoNamesake => Self::NoNamesake,
            UnresolvedClass::ModulePath => Self::ModulePath,
            UnresolvedClass::Unresolved => Self::Unresolved,
        }
    }

    #[inline]
    pub fn to_owned(self, interner: &CorpusInterner) -> UnresolvedClass {
        match self {
            Self::Builtin => UnresolvedClass::Builtin,
            Self::HostGlobal { environment } => UnresolvedClass::HostGlobal {
                environment: interner.resolve_str(environment).to_string(),
            },
            Self::LocalBinding => UnresolvedClass::LocalBinding,
            Self::External { module } => UnresolvedClass::External {
                module: interner.resolve_str(module).to_string(),
            },
            Self::UninferredReceiver => UnresolvedClass::UninferredReceiver,
            Self::UnresolvedMember => UnresolvedClass::UnresolvedMember,
            Self::NoNamesake => UnresolvedClass::NoNamesake,
            Self::ModulePath => UnresolvedClass::ModulePath,
            Self::Unresolved => UnresolvedClass::Unresolved,
        }
    }

    #[inline]
    pub fn as_ref<'a>(self, interner: &'a CorpusInterner) -> UnresolvedClassRef<'a> {
        match self {
            Self::Builtin => UnresolvedClassRef::Builtin,
            Self::HostGlobal { environment } => UnresolvedClassRef::HostGlobal {
                environment: interner.resolve_str(environment),
            },
            Self::LocalBinding => UnresolvedClassRef::LocalBinding,
            Self::External { module } => UnresolvedClassRef::External {
                module: interner.resolve_str(module),
            },
            Self::UninferredReceiver => UnresolvedClassRef::UninferredReceiver,
            Self::UnresolvedMember => UnresolvedClassRef::UnresolvedMember,
            Self::NoNamesake => UnresolvedClassRef::NoNamesake,
            Self::ModulePath => UnresolvedClassRef::ModulePath,
            Self::Unresolved => UnresolvedClassRef::Unresolved,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::HostGlobal { .. } => "host_global",
            Self::LocalBinding => "local_binding",
            Self::External { .. } => "external",
            Self::UninferredReceiver => "uninferred_receiver",
            Self::UnresolvedMember => "unresolved_member",
            Self::NoNamesake => "no_namesake",
            Self::ModulePath => "module_path",
            Self::Unresolved => "unresolved",
        }
    }

    #[inline]
    pub const fn is_explained(self) -> bool {
        matches!(
            self,
            Self::Builtin
                | Self::HostGlobal { .. }
                | Self::External { .. }
                | Self::NoNamesake
                | Self::ModulePath
        )
    }
}

/// Borrowed view of an [`UnresolvedClass`] or [`InternedUnresolvedClass`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnresolvedClassRef<'a> {
    Builtin,
    HostGlobal { environment: &'a str },
    LocalBinding,
    External { module: &'a str },
    UninferredReceiver,
    UnresolvedMember,
    NoNamesake,
    ModulePath,
    Unresolved,
}

impl<'a> UnresolvedClassRef<'a> {
    #[inline]
    pub fn from_class(class: &'a UnresolvedClass) -> Self {
        match class {
            UnresolvedClass::Builtin => Self::Builtin,
            UnresolvedClass::HostGlobal { environment } => Self::HostGlobal {
                environment: environment.as_str(),
            },
            UnresolvedClass::LocalBinding => Self::LocalBinding,
            UnresolvedClass::External { module } => Self::External {
                module: module.as_str(),
            },
            UnresolvedClass::UninferredReceiver => Self::UninferredReceiver,
            UnresolvedClass::UnresolvedMember => Self::UnresolvedMember,
            UnresolvedClass::NoNamesake => Self::NoNamesake,
            UnresolvedClass::ModulePath => Self::ModulePath,
            UnresolvedClass::Unresolved => Self::Unresolved,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::HostGlobal { .. } => "host_global",
            Self::LocalBinding => "local_binding",
            Self::External { .. } => "external",
            Self::UninferredReceiver => "uninferred_receiver",
            Self::UnresolvedMember => "unresolved_member",
            Self::NoNamesake => "no_namesake",
            Self::ModulePath => "module_path",
            Self::Unresolved => "unresolved",
        }
    }

    #[inline]
    pub const fn is_explained(self) -> bool {
        matches!(
            self,
            Self::Builtin
                | Self::HostGlobal { .. }
                | Self::External { .. }
                | Self::NoNamesake
                | Self::ModulePath
        )
    }

    #[inline]
    pub fn to_owned(self) -> UnresolvedClass {
        match self {
            Self::Builtin => UnresolvedClass::Builtin,
            Self::HostGlobal { environment } => UnresolvedClass::HostGlobal {
                environment: environment.to_string(),
            },
            Self::LocalBinding => UnresolvedClass::LocalBinding,
            Self::External { module } => UnresolvedClass::External {
                module: module.to_string(),
            },
            Self::UninferredReceiver => UnresolvedClass::UninferredReceiver,
            Self::UnresolvedMember => UnresolvedClass::UnresolvedMember,
            Self::NoNamesake => UnresolvedClass::NoNamesake,
            Self::ModulePath => UnresolvedClass::ModulePath,
            Self::Unresolved => UnresolvedClass::Unresolved,
        }
    }
}

/// Compact interned representation of [`ResolvedEdge`] storing 4-byte handles
/// instead of heap-allocated `String`s.
#[derive(Debug, Clone)]
pub struct InternedResolvedEdge {
    pub source_file: PathId,
    pub target_file: PathId,
    pub source_symbol: SymbolStrId,
    pub target_symbol: SymbolStrId,
    pub edge_kind: EdgeKind,
    pub confidence: Confidence,
    pub resolution: Option<Arc<Resolution>>,
    pub evidence: Option<Evidence>,
    pub details: Option<SymbolStrId>,
    pub access_mode: Option<AccessMode>,
}

impl InternedResolvedEdge {
    #[inline]
    pub fn from_resolved(
        edge: &ResolvedEdge,
        interner: &mut CorpusInterner,
        pool: &mut ResolutionPool,
    ) -> Self {
        Self {
            source_file: interner.intern_path(&edge.source_file),
            target_file: interner.intern_path(&edge.target_file),
            source_symbol: interner.intern_str(&edge.source_symbol),
            target_symbol: interner.intern_str(&edge.target_symbol),
            edge_kind: edge.edge_kind,
            confidence: edge.confidence,
            resolution: edge.resolution.as_ref().map(|r| pool.dedup(r)),
            evidence: edge.evidence,
            details: interner.intern_opt_str(edge.details.as_deref()),
            access_mode: edge.access_mode,
        }
    }

    #[inline]
    pub fn as_ref<'a>(&'a self, interner: &'a CorpusInterner) -> EdgeRef<'a> {
        EdgeRef {
            source_file: interner.resolve_path(self.source_file),
            target_file: interner.resolve_path(self.target_file),
            source_symbol: interner.resolve_str(self.source_symbol),
            target_symbol: interner.resolve_str(self.target_symbol),
            edge_kind: self.edge_kind,
            confidence: self.confidence,
            resolution: self.resolution.as_deref(),
            evidence: self.evidence,
            details: interner.resolve_opt_str(self.details),
            access_mode: self.access_mode,
        }
    }

    #[inline]
    pub fn to_resolved(&self, interner: &CorpusInterner) -> ResolvedEdge {
        ResolvedEdge {
            source_file: interner.resolve_path(self.source_file).to_string(),
            target_file: interner.resolve_path(self.target_file).to_string(),
            source_symbol: interner.resolve_str(self.source_symbol).to_string(),
            target_symbol: interner.resolve_str(self.target_symbol).to_string(),
            edge_kind: self.edge_kind,
            confidence: self.confidence,
            resolution: self.resolution.clone(),
            evidence: self.evidence,
            details: interner.resolve_opt_str(self.details).map(str::to_string),
            access_mode: self.access_mode,
        }
    }
}

/// Compact interned representation of [`UnresolvedReference`] storing 4-byte
/// handles instead of heap-allocated `String`s.
#[derive(Debug, Clone)]
pub struct InternedUnresolvedReference {
    pub source_file: PathId,
    pub source_symbol: SymbolStrId,
    pub callee_name: SymbolStrId,
    pub kind: UnresolvedKind,
    pub resolution: Arc<Resolution>,
    pub class: InternedUnresolvedClass,
    pub receiver: Option<SymbolStrId>,
    pub site: Option<SiteBytes>,
}

impl InternedUnresolvedReference {
    #[inline]
    pub fn from_unresolved(
        u: &UnresolvedReference,
        interner: &mut CorpusInterner,
        pool: &mut ResolutionPool,
    ) -> Self {
        Self {
            source_file: interner.intern_path(&u.source_file),
            source_symbol: interner.intern_str(&u.source_symbol),
            callee_name: interner.intern_str(&u.callee_name),
            kind: u.kind,
            resolution: pool.dedup(&u.resolution),
            class: InternedUnresolvedClass::from_owned(&u.class, interner),
            receiver: interner.intern_opt_str(u.receiver.as_deref()),
            site: u.site,
        }
    }

    #[inline]
    pub fn as_ref<'a>(&'a self, interner: &'a CorpusInterner) -> UnresolvedRef<'a> {
        UnresolvedRef {
            source_file: interner.resolve_path(self.source_file),
            source_symbol: interner.resolve_str(self.source_symbol),
            callee_name: interner.resolve_str(self.callee_name),
            kind: self.kind,
            resolution: self.resolution.as_ref(),
            class: self.class.as_ref(interner),
            receiver: interner.resolve_opt_str(self.receiver),
            site: self.site,
        }
    }

    #[inline]
    pub fn to_unresolved(&self, interner: &CorpusInterner) -> UnresolvedReference {
        UnresolvedReference {
            source_file: interner.resolve_path(self.source_file).to_string(),
            source_symbol: interner.resolve_str(self.source_symbol).to_string(),
            callee_name: interner.resolve_str(self.callee_name).to_string(),
            kind: self.kind,
            resolution: self.resolution.clone(),
            class: self.class.to_owned(interner),
            receiver: interner.resolve_opt_str(self.receiver).map(str::to_string),
            site: self.site,
        }
    }
}

/// Deduplicates repeated [`Arc<Resolution>`] values across the resolved graph.
///
/// Most unresolved references share a small set of reason strings (e.g.
/// `"unresolved call"`, `"no namesake"`), and many edges target the same
/// `(target_file, target_symbol)`. Deduplicating them collapses >1M separate
/// heap allocations down to a few thousand shared `Arc`s.
#[derive(Debug, Default)]
pub struct ResolutionPool {
    /// Fast exact-dedup table for the overwhelmingly common
    /// `Resolution::Unresolved { reason }` variant.
    unresolved_reasons: HashMap<String, Arc<Resolution>>,
    /// Fast exact-dedup table for `Resolution::SameFile` / `SamePackage` /
    /// `UniqueGlobal` / `ImportScoped` / `ReceiverType` keyed by 64-bit hash
    /// of `(discriminant, target_file, target_symbol)` with equality check.
    by_hash: HashMap<u64, Vec<Arc<Resolution>>>,
}

impl ResolutionPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dedup(&mut self, res: &Arc<Resolution>) -> Arc<Resolution> {
        match res.as_ref() {
            Resolution::Unresolved { reason } => {
                if let Some(existing) = self.unresolved_reasons.get(reason.as_str()) {
                    return Arc::clone(existing);
                }
                let arc = Arc::clone(res);
                self.unresolved_reasons
                    .insert(reason.clone(), Arc::clone(&arc));
                arc
            }
            // Large candidate-list variants are already shared via Arc across
            // fan-out edges by the resolver; deduplicating them by small
            // discriminant+target avoids hashing huge candidate lists.
            Resolution::AmbiguousGlobal { .. }
            | Resolution::CappedGlobal { .. }
            | Resolution::Dispatch { .. }
            | Resolution::LanguageServerDispatch { .. }
            | Resolution::ScipDispatch { .. } => Arc::clone(res),
            other => {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                std::mem::discriminant(other).hash(&mut hasher);
                if let Some((file, sym)) = other.target() {
                    file.hash(&mut hasher);
                    sym.hash(&mut hasher);
                }
                let h = hasher.finish();
                let bucket = self.by_hash.entry(h).or_default();
                for existing in bucket.iter() {
                    if existing.as_ref() == other {
                        return Arc::clone(existing);
                    }
                }
                let arc = Arc::clone(res);
                if bucket.len() < 8 {
                    bucket.push(Arc::clone(&arc));
                }
                arc
            }
        }
    }
}

/// Zero-allocation borrowed view of one resolved edge (from either
/// [`ResolutionResult`] or [`InternedResolutionResult`]).
#[derive(Debug, Clone, Copy)]
pub struct EdgeRef<'a> {
    pub source_file: &'a str,
    pub target_file: &'a str,
    pub source_symbol: &'a str,
    pub target_symbol: &'a str,
    pub edge_kind: EdgeKind,
    pub confidence: Confidence,
    pub resolution: Option<&'a Resolution>,
    pub evidence: Option<Evidence>,
    pub details: Option<&'a str>,
    pub access_mode: Option<AccessMode>,
}

impl<'a> EdgeRef<'a> {
    #[inline]
    pub fn from_resolved(edge: &'a ResolvedEdge) -> Self {
        Self {
            source_file: edge.source_file.as_str(),
            target_file: edge.target_file.as_str(),
            source_symbol: edge.source_symbol.as_str(),
            target_symbol: edge.target_symbol.as_str(),
            edge_kind: edge.edge_kind,
            confidence: edge.confidence,
            resolution: edge.resolution.as_deref(),
            evidence: edge.evidence,
            details: edge.details.as_deref(),
            access_mode: edge.access_mode,
        }
    }
}

/// Zero-allocation borrowed view of one unresolved reference (from either
/// [`ResolutionResult`] or [`InternedResolutionResult`]).
#[derive(Debug, Clone, Copy)]
pub struct UnresolvedRef<'a> {
    pub source_file: &'a str,
    pub source_symbol: &'a str,
    pub callee_name: &'a str,
    pub kind: UnresolvedKind,
    pub resolution: &'a Resolution,
    pub class: UnresolvedClassRef<'a>,
    pub receiver: Option<&'a str>,
    pub site: Option<SiteBytes>,
}

impl<'a> UnresolvedRef<'a> {
    #[inline]
    pub fn from_unresolved(u: &'a UnresolvedReference) -> Self {
        Self {
            source_file: u.source_file.as_str(),
            source_symbol: u.source_symbol.as_str(),
            callee_name: u.callee_name.as_str(),
            kind: u.kind,
            resolution: u.resolution.as_ref(),
            class: UnresolvedClassRef::from_class(&u.class),
            receiver: u.receiver.as_deref(),
            site: u.site,
        }
    }
}

/// Read-only view over a resolved graph, implemented for both
/// [`ResolutionResult`] (owned `String`s) and [`InternedResolutionResult`]
/// (4-byte [`PathId`] / [`SymbolStrId`] handles).
///
/// Allows Stage 3 (`devmap-analyze`, `architecture`) and Stage 4 (`write.rs`,
/// `scoped_attribution`, `delta_reuse`) to share one single implementation with
/// zero `String` cloning.
pub trait ResolutionView {
    fn edge_count(&self) -> usize;
    fn unresolved_count(&self) -> usize;
    fn edge_at(&self, index: usize) -> EdgeRef<'_>;
    fn unresolved_at(&self, index: usize) -> UnresolvedRef<'_>;
    fn budget_gaps_view(&self) -> Vec<ResolutionBudgetGap>;

    #[inline]
    fn edges_len(&self) -> usize {
        self.edge_count()
    }

    #[inline]
    fn unresolved_len(&self) -> usize {
        self.unresolved_count()
    }

    #[inline]
    fn edges_iter(&self) -> ResolutionEdgesIter<'_, Self>
    where
        Self: Sized,
    {
        self.edges_view()
    }

    #[inline]
    fn unresolved_iter(&self) -> ResolutionUnresolvedIter<'_, Self>
    where
        Self: Sized,
    {
        self.unresolved_view()
    }

    #[inline]
    fn edges_view(&self) -> ResolutionEdgesIter<'_, Self>
    where
        Self: Sized,
    {
        ResolutionEdgesIter {
            view: self,
            index: 0,
            len: self.edge_count(),
        }
    }

    #[inline]
    fn unresolved_view(&self) -> ResolutionUnresolvedIter<'_, Self>
    where
        Self: Sized,
    {
        ResolutionUnresolvedIter {
            view: self,
            index: 0,
            len: self.unresolved_count(),
        }
    }
}

pub struct ResolutionEdgesIter<'a, R: ResolutionView + ?Sized> {
    view: &'a R,
    index: usize,
    len: usize,
}

impl<'a, R: ResolutionView + ?Sized> Iterator for ResolutionEdgesIter<'a, R> {
    type Item = EdgeRef<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index < self.len {
            let item = self.view.edge_at(self.index);
            self.index += 1;
            Some(item)
        } else {
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len - self.index;
        (rem, Some(rem))
    }
}

impl<'a, R: ResolutionView + ?Sized> ExactSizeIterator for ResolutionEdgesIter<'a, R> {}

pub struct ResolutionUnresolvedIter<'a, R: ResolutionView + ?Sized> {
    view: &'a R,
    index: usize,
    len: usize,
}

impl<'a, R: ResolutionView + ?Sized> Iterator for ResolutionUnresolvedIter<'a, R> {
    type Item = UnresolvedRef<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index < self.len {
            let item = self.view.unresolved_at(self.index);
            self.index += 1;
            Some(item)
        } else {
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len - self.index;
        (rem, Some(rem))
    }
}

impl<'a, R: ResolutionView + ?Sized> ExactSizeIterator for ResolutionUnresolvedIter<'a, R> {}

impl ResolutionView for ResolutionResult {
    #[inline]
    fn edge_count(&self) -> usize {
        self.edges.len()
    }

    #[inline]
    fn unresolved_count(&self) -> usize {
        self.unresolved.len()
    }

    #[inline]
    fn edge_at(&self, index: usize) -> EdgeRef<'_> {
        EdgeRef::from_resolved(&self.edges[index])
    }

    #[inline]
    fn unresolved_at(&self, index: usize) -> UnresolvedRef<'_> {
        UnresolvedRef::from_unresolved(&self.unresolved[index])
    }

    fn budget_gaps_view(&self) -> Vec<ResolutionBudgetGap> {
        self.budget_gaps()
    }
}

/// Complete resolved graph with all file paths and symbol/callee/receiver
/// strings interned in a single [`CorpusInterner`].
#[derive(Debug, Clone, Default)]
pub struct InternedResolutionResult {
    pub interner: CorpusInterner,
    pub edges: Vec<InternedResolvedEdge>,
    pub unresolved: Vec<InternedUnresolvedReference>,
    pub receiver_types: BTreeMap<String, String>,
    pub reexport_chains: BTreeMap<String, String>,
}

impl InternedResolutionResult {
    /// Convert an owned [`ResolutionResult`] into an [`InternedResolutionResult`].
    pub fn from_resolution_result(result: ResolutionResult) -> Self {
        let mut interner = CorpusInterner::new();
        let mut pool = ResolutionPool::new();
        let mut edges = Vec::with_capacity(result.edges.len());
        for edge in &result.edges {
            edges.push(InternedResolvedEdge::from_resolved(
                edge,
                &mut interner,
                &mut pool,
            ));
        }
        let mut unresolved = Vec::with_capacity(result.unresolved.len());
        for u in &result.unresolved {
            unresolved.push(InternedUnresolvedReference::from_unresolved(
                u,
                &mut interner,
                &mut pool,
            ));
        }
        Self {
            interner,
            edges,
            unresolved,
            receiver_types: result.receiver_types,
            reexport_chains: result.reexport_chains,
        }
    }

    /// Materialize an owned [`ResolutionResult`] (used by parity tests and
    /// legacy callers).
    pub fn to_resolution_result(&self) -> ResolutionResult {
        ResolutionResult {
            edges: self
                .edges
                .iter()
                .map(|e| e.to_resolved(&self.interner))
                .collect(),
            unresolved: self
                .unresolved
                .iter()
                .map(|u| u.to_unresolved(&self.interner))
                .collect(),
            receiver_types: self.receiver_types.clone(),
            reexport_chains: self.reexport_chains.clone(),
        }
    }

    /// Finalize an interned resolution graph from streamed per-file interned
    /// edges and unresolved rows AFTER [`crate::Resolver`] has been dropped.
    ///
    /// Applies synthetic `post_pass_edges`, the `inert_values` rewrite
    /// (`Calls` -> `References`), deterministic stable `par_sort_by` + dedup
    /// comparing resolved `&str` slices (identical to
    /// [`StreamedResolutionSummary::finalize`]).
    pub fn finalize_from_streamed(
        summary: StreamedResolutionSummary,
        mut interner: CorpusInterner,
        mut pool: ResolutionPool,
        mut edges: Vec<InternedResolvedEdge>,
        mut unresolved: Vec<InternedUnresolvedReference>,
    ) -> Self {
        edges.reserve(summary.post_pass_edges.len());
        for post_edge in &summary.post_pass_edges {
            edges.push(InternedResolvedEdge::from_resolved(
                post_edge,
                &mut interner,
                &mut pool,
            ));
        }
        drop(pool);

        if !summary.inert_values.is_empty() {
            let inert_ids: std::collections::HashSet<SymbolStrId> = summary
                .inert_values
                .iter()
                .filter_map(|name| interner.lookup_str(name))
                .collect();
            if !inert_ids.is_empty() {
                for edge in edges.iter_mut() {
                    if edge.edge_kind == EdgeKind::Calls && inert_ids.contains(&edge.target_symbol)
                    {
                        edge.edge_kind = EdgeKind::References;
                    }
                }
            }
        }

        // Stable parallel sort comparing resolved `&str` slices so numeric
        // interned IDs never affect output order.
        edges.par_sort_by(|left, right| interned_edge_order(&interner, left, right));
        edges.dedup_by(|left, right| interned_edges_equal(left, right));

        unresolved.par_sort_by(|left, right| interned_unresolved_order(&interner, left, right));

        Self {
            interner,
            edges,
            unresolved,
            receiver_types: summary.receiver_types,
            reexport_chains: summary.reexport_chains,
        }
    }

    /// Exact parity with [`ResolutionResult::budget_gaps`].
    pub fn budget_gaps(&self) -> Vec<ResolutionBudgetGap> {
        #[derive(Default)]
        struct Acc {
            truncated: BTreeMap<String, BTreeMap<u64, usize>>,
            skipped: BTreeSet<String>,
            sites: usize,
        }
        let mut by_limit: BTreeMap<String, Acc> = BTreeMap::new();
        for row in &self.unresolved {
            let Resolution::CappedGlobal {
                candidates,
                total,
                limit,
                ..
            } = row.resolution.as_ref()
            else {
                continue;
            };
            let acc = by_limit.entry(limit.to_string()).or_default();
            acc.sites += 1;
            let callee = self.interner.resolve_str(row.callee_name);
            match total {
                Some(total) => {
                    let lost = total.saturating_sub(candidates.len());
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    total.hash(&mut hasher);
                    candidates.hash(&mut hasher);
                    acc.truncated
                        .entry(callee.to_string())
                        .or_default()
                        .insert(hasher.finish(), lost);
                }
                None => {
                    acc.skipped.insert(callee.to_string());
                }
            }
        }
        by_limit
            .into_iter()
            .map(|(limit, acc)| {
                let names: BTreeSet<&String> =
                    acc.truncated.keys().chain(acc.skipped.iter()).collect();
                ResolutionBudgetGap {
                    limit,
                    names_truncated: acc.truncated.len(),
                    candidates_dropped: acc
                        .truncated
                        .values()
                        .map(|lists| lists.values().sum::<usize>())
                        .sum(),
                    names_skipped: acc.skipped.len(),
                    sites: acc.sites,
                    names_total: names.len(),
                    sample_names: ResolutionBudgetGap::bounded_sample(names),
                }
            })
            .collect()
    }

    /// Approximate heap bytes used by the interner and interned vectors.
    pub fn approx_heap_bytes(&self) -> usize {
        self.interner.heap_bytes()
            + self.edges.capacity() * std::mem::size_of::<InternedResolvedEdge>()
            + self.unresolved.capacity() * std::mem::size_of::<InternedUnresolvedReference>()
    }

    /// Extract an owned [`ResolutionResult`] restricted to edges touching
    /// `paths` (source or target) plus `extra_wired_to` touching `paths`, and
    /// unresolved rows whose `source_file` is in `paths`.
    pub fn extract_scoped_resolution(
        &self,
        paths: &BTreeSet<String>,
        extra_wired_to: &[ResolvedEdge],
    ) -> ResolutionResult {
        let mut edges: Vec<ResolvedEdge> = self
            .edges
            .iter()
            .filter(|e| {
                let sf = self.interner.resolve_path(e.source_file);
                let tf = self.interner.resolve_path(e.target_file);
                paths.contains(sf) || paths.contains(tf)
            })
            .map(|e| e.to_resolved(&self.interner))
            .collect();
        for e in extra_wired_to {
            if paths.contains(&e.source_file) || paths.contains(&e.target_file) {
                edges.push(e.clone());
            }
        }
        let unresolved: Vec<UnresolvedReference> = self
            .unresolved
            .iter()
            .filter(|u| paths.contains(self.interner.resolve_path(u.source_file)))
            .map(|u| u.to_unresolved(&self.interner))
            .collect();
        ResolutionResult {
            edges,
            receiver_types: BTreeMap::new(),
            reexport_chains: BTreeMap::new(),
            unresolved,
        }
    }

    /// Apply a [`crate::resolver::DeltaResolutionPatch`] in place with exact
    /// parity to [`crate::resolver::ResolutionEdgesSnapshot::apply_delta`].
    pub fn apply_delta_patch(&mut self, patch: crate::resolver::DeltaResolutionPatch) {
        let removed_ids: std::collections::HashSet<PathId> = patch
            .removed_or_target
            .iter()
            .filter_map(|p| self.interner.lookup_path(p))
            .collect();

        self.edges
            .retain(|e| !removed_ids.contains(&e.source_file) && e.edge_kind != EdgeKind::WiredTo);
        self.unresolved
            .retain(|u| !removed_ids.contains(&u.source_file));

        let mut pool = ResolutionPool::new();
        self.edges.reserve(patch.new_edges.len());
        for edge in &patch.new_edges {
            self.edges.push(InternedResolvedEdge::from_resolved(
                edge,
                &mut self.interner,
                &mut pool,
            ));
        }
        self.unresolved.reserve(patch.new_unresolved.len());
        for u in &patch.new_unresolved {
            self.unresolved
                .push(InternedUnresolvedReference::from_unresolved(
                    u,
                    &mut self.interner,
                    &mut pool,
                ));
        }
        drop(pool);

        let interner = &self.interner;
        self.edges
            .par_sort_by(|left, right| interned_edge_order(interner, left, right));
        self.edges
            .dedup_by(|left, right| interned_edges_equal(left, right));
        self.unresolved
            .par_sort_by(|left, right| interned_unresolved_order(interner, left, right));

        self.receiver_types = patch.receiver_types;
        self.reexport_chains = patch.reexport_chains;
    }
}

impl ResolutionView for InternedResolutionResult {
    #[inline]
    fn edge_count(&self) -> usize {
        self.edges.len()
    }

    #[inline]
    fn unresolved_count(&self) -> usize {
        self.unresolved.len()
    }

    #[inline]
    fn edge_at(&self, index: usize) -> EdgeRef<'_> {
        self.edges[index].as_ref(&self.interner)
    }

    #[inline]
    fn unresolved_at(&self, index: usize) -> UnresolvedRef<'_> {
        self.unresolved[index].as_ref(&self.interner)
    }

    fn budget_gaps_view(&self) -> Vec<ResolutionBudgetGap> {
        self.budget_gaps()
    }
}

#[inline]
fn cmp_path(interner: &CorpusInterner, a: PathId, b: PathId) -> std::cmp::Ordering {
    if a == b {
        std::cmp::Ordering::Equal
    } else {
        interner.resolve_path(a).cmp(interner.resolve_path(b))
    }
}

#[inline]
fn cmp_str(interner: &CorpusInterner, a: SymbolStrId, b: SymbolStrId) -> std::cmp::Ordering {
    if a == b {
        std::cmp::Ordering::Equal
    } else {
        interner.resolve_str(a).cmp(interner.resolve_str(b))
    }
}

#[inline]
fn cmp_opt_str(
    interner: &CorpusInterner,
    a: Option<SymbolStrId>,
    b: Option<SymbolStrId>,
) -> std::cmp::Ordering {
    if a == b {
        std::cmp::Ordering::Equal
    } else {
        interner
            .resolve_opt_str(a)
            .cmp(&interner.resolve_opt_str(b))
    }
}

#[inline]
fn interned_edges_equal(left: &InternedResolvedEdge, right: &InternedResolvedEdge) -> bool {
    left.source_file == right.source_file
        && left.source_symbol == right.source_symbol
        && left.target_file == right.target_file
        && left.target_symbol == right.target_symbol
        && left.edge_kind == right.edge_kind
        && left.confidence == right.confidence
        && left.resolution == right.resolution
        && left.details == right.details
}

fn interned_edge_order(
    interner: &CorpusInterner,
    left: &InternedResolvedEdge,
    right: &InternedResolvedEdge,
) -> std::cmp::Ordering {
    cmp_path(interner, left.source_file, right.source_file)
        .then_with(|| cmp_str(interner, left.source_symbol, right.source_symbol))
        .then_with(|| cmp_path(interner, left.target_file, right.target_file))
        .then_with(|| cmp_str(interner, left.target_symbol, right.target_symbol))
        .then_with(|| {
            if left.edge_kind == right.edge_kind {
                std::cmp::Ordering::Equal
            } else {
                format!("{:?}", left.edge_kind).cmp(&format!("{:?}", right.edge_kind))
            }
        })
        .then_with(|| {
            left.confidence
                .0
                .to_bits()
                .cmp(&right.confidence.0.to_bits())
        })
        .then_with(|| {
            if left.resolution == right.resolution {
                std::cmp::Ordering::Equal
            } else {
                format!("{:?}", left.resolution).cmp(&format!("{:?}", right.resolution))
            }
        })
        .then_with(|| cmp_opt_str(interner, left.details, right.details))
}

fn interned_unresolved_order(
    interner: &CorpusInterner,
    left: &InternedUnresolvedReference,
    right: &InternedUnresolvedReference,
) -> std::cmp::Ordering {
    cmp_path(interner, left.source_file, right.source_file)
        .then_with(|| cmp_str(interner, left.source_symbol, right.source_symbol))
        .then_with(|| cmp_str(interner, left.callee_name, right.callee_name))
}

/// Optional per-chunk sidecar writer invoked by [`InterningResolutionChunkSink`]
/// so Stage 2 can keep resolved edges compactly interned in RAM while streaming
/// `unresolved` references and `file_index_deps` directly to temporary disk
/// sidecars.
pub trait ResolutionSidecarWriter {
    /// Truncate/reset any temporary sidecar streams when Stage 2 retries from
    /// scratch (e.g., on resolution-reuse fallback).
    fn reset_for_retry(&mut self) -> Result<(), String>;

    /// Consume or stream `unresolved` and `index_deps` for a Stage 2 chunk.
    /// Implementations may take `file.unresolved` to avoid cloning, while
    /// leaving `file.edges` intact for [`InterningResolutionChunkSink`] to intern.
    fn accept_chunk(&mut self, chunk: &mut [ChunkFileOutput<'_>]) -> Result<(), String>;
}

impl ResolutionSidecarWriter for () {
    fn reset_for_retry(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn accept_chunk(&mut self, _chunk: &mut [ChunkFileOutput<'_>]) -> Result<(), String> {
        Ok(())
    }
}

/// [`ResolutionChunkSink`] that interns each Stage 2 chunk directly into
/// compact [`InternedResolvedEdge`] (and optionally [`InternedUnresolvedReference`])
/// vectors backed by a [`CorpusInterner`] and [`ResolutionPool`].
///
/// When constructed via [`Self::with_sidecar`], resolved `edges` remain
/// compactly interned in RAM while `unresolved` references and `file_index_deps`
/// are streamed straight into temporary disk sidecars via `S`.
pub struct InterningResolutionChunkSink<S = ()> {
    interner: CorpusInterner,
    pool: ResolutionPool,
    edges: Vec<InternedResolvedEdge>,
    unresolved: Vec<InternedUnresolvedReference>,
    file_index_deps: Vec<(PathId, Vec<u64>)>,
    collect_deps: bool,
    sidecar: Option<S>,
}

impl InterningResolutionChunkSink<()> {
    pub fn new(collect_deps: bool) -> Self {
        Self {
            interner: CorpusInterner::new(),
            pool: ResolutionPool::new(),
            edges: Vec::new(),
            unresolved: Vec::new(),
            file_index_deps: Vec::new(),
            collect_deps,
            sidecar: None,
        }
    }

    #[allow(clippy::type_complexity)]
    pub fn into_parts(
        self,
    ) -> (
        CorpusInterner,
        ResolutionPool,
        Vec<InternedResolvedEdge>,
        Vec<InternedUnresolvedReference>,
        BTreeMap<String, Vec<u64>>,
    ) {
        let mut deps = BTreeMap::new();
        for (path_id, buckets) in self.file_index_deps {
            deps.insert(self.interner.resolve_path(path_id).to_string(), buckets);
        }
        (self.interner, self.pool, self.edges, self.unresolved, deps)
    }
}

impl<S: ResolutionSidecarWriter> InterningResolutionChunkSink<S> {
    /// Construct a streaming interning sink that retains interned `edges` in
    /// RAM while forwarding `unresolved` references and `file_index_deps` to
    /// `sidecar`.
    pub fn with_sidecar(sidecar: S) -> Self {
        Self {
            interner: CorpusInterner::new(),
            pool: ResolutionPool::new(),
            edges: Vec::new(),
            unresolved: Vec::new(),
            file_index_deps: Vec::new(),
            collect_deps: false,
            sidecar: Some(sidecar),
        }
    }

    /// Consume the sink and return the interned `edges` alongside the
    /// populated sidecar writer so the caller can finalize its temp files.
    pub fn into_parts_with_sidecar(
        self,
    ) -> (CorpusInterner, ResolutionPool, Vec<InternedResolvedEdge>, S) {
        let sidecar = self
            .sidecar
            .expect("with_sidecar always populates the sidecar writer");
        (self.interner, self.pool, self.edges, sidecar)
    }
}

impl<S: ResolutionSidecarWriter> ResolutionChunkSink for InterningResolutionChunkSink<S> {
    fn reset_for_retry(&mut self) -> Result<(), String> {
        self.edges.clear();
        self.unresolved.clear();
        self.file_index_deps.clear();
        if let Some(sidecar) = self.sidecar.as_mut() {
            sidecar.reset_for_retry()?;
        }
        Ok(())
    }

    fn accept_chunk(&mut self, mut chunk: Vec<ChunkFileOutput<'_>>) -> Result<(), String> {
        let extra_edges: usize = chunk.iter().map(|f| f.edges.len()).sum();
        self.edges.reserve(extra_edges);
        if let Some(sidecar) = self.sidecar.as_mut() {
            sidecar.accept_chunk(&mut chunk)?;
            for file in chunk {
                for edge in &file.edges {
                    self.edges.push(InternedResolvedEdge::from_resolved(
                        edge,
                        &mut self.interner,
                        &mut self.pool,
                    ));
                }
            }
            return Ok(());
        }
        let extra_unresolved: usize = chunk.iter().map(|f| f.unresolved.len()).sum();
        self.unresolved.reserve(extra_unresolved);
        for file in chunk {
            let path_id = self.interner.intern_path(file.file_path);
            if self.collect_deps {
                self.file_index_deps
                    .push((path_id, file.index_deps.iter().map(|(b, _)| *b).collect()));
            }
            for edge in &file.edges {
                self.edges.push(InternedResolvedEdge::from_resolved(
                    edge,
                    &mut self.interner,
                    &mut self.pool,
                ));
            }
            for u in &file.unresolved {
                self.unresolved
                    .push(InternedUnresolvedReference::from_unresolved(
                        u,
                        &mut self.interner,
                        &mut self.pool,
                    ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interned_resolution_round_trips_identically() {
        let res = ResolutionResult {
            edges: vec![ResolvedEdge::resolved(
                "src/a.rs".into(),
                "src/b.rs".into(),
                "a::caller".into(),
                "b::callee".into(),
                EdgeKind::Calls,
                Arc::new(Resolution::ImportScoped {
                    target_symbol: "b::callee".into(),
                    target_file: "src/b.rs".into(),
                    imported_from: "crate::b".into(),
                }),
                Some("call".into()),
            )],
            unresolved: vec![UnresolvedReference {
                source_file: "src/a.rs".into(),
                source_symbol: "a::caller".into(),
                callee_name: "unknown_fn".into(),
                kind: UnresolvedKind::Call,
                resolution: Arc::new(Resolution::Unresolved {
                    reason: "no match".into(),
                }),
                class: UnresolvedClass::External {
                    module: "serde".into(),
                },
                receiver: Some("serde".into()),
                site: Some(SiteBytes { start: 10, end: 20 }),
            }],
            receiver_types: BTreeMap::new(),
            reexport_chains: BTreeMap::new(),
        };

        let interned = InternedResolutionResult::from_resolution_result(res.clone());
        let round_tripped = interned.to_resolution_result();
        assert_eq!(round_tripped.edges.len(), res.edges.len());
        assert_eq!(round_tripped.edges[0].source_file, res.edges[0].source_file);
        assert_eq!(
            round_tripped.edges[0].target_symbol,
            res.edges[0].target_symbol
        );
        assert_eq!(round_tripped.edges[0].details, res.edges[0].details);
        assert_eq!(round_tripped.unresolved, res.unresolved);
        assert_eq!(interned.edge_count(), 1);
        assert_eq!(interned.unresolved_count(), 1);
        assert_eq!(interned.edge_at(0).source_file, "src/a.rs");
        assert_eq!(interned.unresolved_at(0).callee_name, "unknown_fn");
    }
}
