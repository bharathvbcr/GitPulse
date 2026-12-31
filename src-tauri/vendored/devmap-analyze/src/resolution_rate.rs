//! How much of what the resolver tried to attribute, it attributed.
//!
//! Every number this needs was already being counted and nothing divided. The
//! CLI tallied six unresolved classes and printed them beside an edge total;
//! there was no `resolution_rate` anywhere in the kernel or the Python surface.
//! Raw counts leave the arithmetic to a reader who will not do it, and the
//! quantity that matters — "of the sites we tried to bind, how many did we" —
//! was therefore never observed by anything.
//!
//! Two consequences follow from publishing it:
//!
//! * A language with no call extractor sits at zero, visibly. W0.2's entire bug
//!   class — CFML and Terraform reporting full coverage while contributing no
//!   call edges — would have surfaced here without anyone going looking.
//! * A grammar bump that quietly stops matching a node kind tanks one
//!   language's rate while passing every identity fixture, which is the
//!   regression golden files structurally cannot catch.

use devmap_extract::model::{EdgeKind, Extraction};
use devmap_extract::wiring::is_vendored_path;
use devmap_resolve::interned::{EdgeRef, ResolutionView, UnresolvedClassRef, UnresolvedRef};
use devmap_resolve::model::{Resolution, ResolutionResult, UnresolvedClass};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Permille rather than a float, and `Option` rather than a sentinel.
///
/// Integer permille because this number is compared for equality by a CI fence
/// and a ratchet baseline, and float comparison across a serialization round
/// trip is how a fence starts firing on noise — the same reason
/// `EXTRACTED_FLOOR_MILLIS` exists.
///
/// `None` means **no site was attempted**, which is not the same as every site
/// failing. A corpus of Markdown attempts nothing; reporting it at 0 would say
/// the resolver failed on everything it tried, and reporting it at 1000 would
/// say it succeeded at everything. Both are claims about work that never
/// happened.
pub type Permille = Option<u32>;

fn permille(numerator: usize, denominator: usize) -> Permille {
    if denominator == 0 {
        return None;
    }
    // Rounds toward zero. A rate one site short of perfect must not render as
    // 1000, or the fence cannot tell "resolved everything" from "resolved all
    // but one of forty thousand".
    Some(((numerator as u128 * 1000) / denominator as u128) as u32)
}

/// The 9-class unresolved taxonomy tracking exact counts across classes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedTaxonomy {
    pub builtin: usize,
    pub host_global: usize,
    pub local_binding: usize,
    pub external: usize,
    pub uninferred_receiver: usize,
    pub unresolved_member: usize,
    pub no_namesake: usize,
    pub module_path: usize,
    pub unresolved: usize,
}

impl UnresolvedTaxonomy {
    pub fn record(&mut self, class: &UnresolvedClass) {
        match class {
            UnresolvedClass::Builtin => self.builtin += 1,
            UnresolvedClass::HostGlobal { .. } => self.host_global += 1,
            UnresolvedClass::LocalBinding => self.local_binding += 1,
            UnresolvedClass::External { .. } => self.external += 1,
            UnresolvedClass::UninferredReceiver => self.uninferred_receiver += 1,
            UnresolvedClass::UnresolvedMember => self.unresolved_member += 1,
            UnresolvedClass::NoNamesake => self.no_namesake += 1,
            UnresolvedClass::ModulePath => self.module_path += 1,
            UnresolvedClass::Unresolved => self.unresolved += 1,
        }
    }

    pub fn record_ref(&mut self, class: UnresolvedClassRef<'_>) {
        match class {
            UnresolvedClassRef::Builtin => self.builtin += 1,
            UnresolvedClassRef::HostGlobal { .. } => self.host_global += 1,
            UnresolvedClassRef::LocalBinding => self.local_binding += 1,
            UnresolvedClassRef::External { .. } => self.external += 1,
            UnresolvedClassRef::UninferredReceiver => self.uninferred_receiver += 1,
            UnresolvedClassRef::UnresolvedMember => self.unresolved_member += 1,
            UnresolvedClassRef::NoNamesake => self.no_namesake += 1,
            UnresolvedClassRef::ModulePath => self.module_path += 1,
            UnresolvedClassRef::Unresolved => self.unresolved += 1,
        }
    }

    pub fn add_tier_counts(&mut self, tiers: &devmap_resolve::UnresolvedTierCounts) {
        self.builtin += tiers.builtin;
        self.host_global += tiers.host_global;
        self.local_binding += tiers.local_binding;
        self.external += tiers.external;
        self.uninferred_receiver += tiers.uninferred_receiver;
        self.unresolved_member += tiers.unresolved_member;
        self.no_namesake += tiers.no_namesake;
        self.module_path += tiers.module_path;
        self.unresolved += tiers.unattributed;
    }

    pub fn total(&self) -> usize {
        self.builtin
            + self.host_global
            + self.local_binding
            + self.external
            + self.uninferred_receiver
            + self.unresolved_member
            + self.no_namesake
            + self.module_path
            + self.unresolved
    }

    /// Evaluates Normalized Defect Rate (D_norm).
    /// D_norm = (|Unresolved| + |ModulePath|) / (|Calls_total| - |NoNamesake| - |Builtin| - |HostGlobal| - |External| - |LocalBinding|)
    pub fn d_norm(&self, resolved_sites: usize) -> Option<f64> {
        let total_calls = resolved_sites + self.total();
        let exclusions =
            self.no_namesake + self.builtin + self.host_global + self.external + self.local_binding;
        if total_calls <= exclusions {
            return None;
        }
        let denominator = total_calls - exclusions;
        let numerator = self.unresolved + self.module_path;
        Some(numerator as f64 / denominator as f64)
    }

    pub fn d_norm_permille(&self, resolved_sites: usize) -> Permille {
        let total_calls = resolved_sites + self.total();
        let exclusions =
            self.no_namesake + self.builtin + self.host_global + self.external + self.local_binding;
        if total_calls <= exclusions {
            return None;
        }
        let denominator = total_calls - exclusions;
        let numerator = self.unresolved + self.module_path;
        permille(numerator, denominator)
    }
}

/// One language's share of the attribution work.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageResolution {
    /// Whether this build has a call extractor for the language at all.
    ///
    /// Carried on the row because without it a `None` rate is unreadable: HCL
    /// and a language that simply happens to make no calls both render as "not
    /// measured", and only one of them is a hole in the kernel. This is the
    /// field that turns the breakdown into the readout W0.2's bug class would
    /// have surfaced in.
    #[serde(default)]
    pub extracts_calls: bool,
    /// The capabilities this build does **not** have for the language, by name.
    ///
    /// `Capability::Heritage` and `Capability::References` had no production
    /// reader at all: two of the registry's four bits were declared, maintained
    /// and bidirectionally tested, and consulted by nobody — which is half the
    /// registry sitting in the state the constant it replaced was condemned for,
    /// minus the wrongness. This is the reader, and it is the same sentence
    /// `extracts_calls` already makes: an empty answer from a blind extractor
    /// and an empty answer from a language that simply has none of the thing
    /// must not render alike. A Pascal corpus with no `Extends` edges is not a
    /// Pascal corpus with no inheritance.
    ///
    /// Both projections come from one `Capabilities` value, so `extracts_calls`
    /// cannot disagree with the absence of `"calls"` here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blind_to: Vec<String>,
    /// Attribution sites that produced at least one edge.
    pub resolved_sites: usize,
    /// Sites the ladder gave up on, all six classes.
    pub unresolved_sites: usize,
    /// Of those, the ones that are explained rather than failed: `Builtin`,
    /// `HostGlobal`, `External`. See [`ResolutionRate::net_permille`].
    pub explained_sites: usize,
    /// Exact 9-class unresolved taxonomy breakdown.
    #[serde(default)]
    pub taxonomy: UnresolvedTaxonomy,
    /// `None` when `extracts_calls` is false: a language with no call extractor
    /// attributed no call, so a figure here would score missing work as perfect.
    pub gross_permille: Permille,
    /// `None` when `extracts_calls` is false, for the same reason.
    pub net_permille: Permille,
}

impl LanguageResolution {
    pub fn d_norm(&self) -> Option<f64> {
        self.taxonomy.d_norm(self.resolved_sites)
    }

    pub fn d_norm_permille(&self) -> Permille {
        self.taxonomy.d_norm_permille(self.resolved_sites)
    }
}

/// The corpus rate, and the same figure per language.
///
/// The per-language breakdown is the half that is actionable: a corpus figure
/// moving from 0.81 to 0.79 tells a reader nothing about where to look, and
/// "Kotlin fell from 0.74 to 0.02" names the grammar that broke.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolutionRate {
    pub resolved_sites: usize,
    pub unresolved_sites: usize,
    pub explained_sites: usize,
    /// `resolved / (resolved + every unresolved site)`.
    ///
    /// The pessimistic figure. It charges `print` and `setTimeout` as misses,
    /// which they are not, so it is dominated by how much of the language's
    /// standard library a corpus happens to use.
    pub gross_permille: Permille,
    /// `resolved / (resolved + unresolved - explained)`.
    ///
    /// The figure worth ratcheting. `Builtin`, `HostGlobal`, `External`,
    /// `NoNamesake` and `ModulePath` are misses with affirmative evidence
    /// behind them — the language declares the name, the runtime does, an
    /// import proves it comes from outside the corpus, the corpus has no
    /// symbol of that name, or the receiver is a module path rather than a
    /// value — and no amount of extractor work will ever bind them.
    ///
    /// `LocalBinding` is deliberately **kept in the denominator** even though
    /// it is also explained. A call to a value the enclosing function declares
    /// is something the kernel could in principle bind, to that declaration;
    /// excluding it would flatter a number whose whole purpose is to be
    /// ratcheted upward.
    ///
    /// Both corpus permille figures cover **measured** work only: languages
    /// with a call extractor, outside vendored paths. The site counts above
    /// stay raw totals so `unresolved_sites` keeps equalling
    /// `unresolved_calls`, which the attribution-coverage disclosure checks.
    pub net_permille: Permille,
    pub by_language: BTreeMap<String, LanguageResolution>,
    /// Attribution sites (resolved plus unresolved) in vendored files, per
    /// `devmap_extract::wiring::is_vendored_path`. Counted in the totals,
    /// absent from `by_language` and from both permille figures: a vendored
    /// file is not this repository's code.
    #[serde(default, deserialize_with = "null_as_default")]
    pub vendored_sites: usize,
    /// Grammar-read files under vendored paths.
    #[serde(default, deserialize_with = "null_as_default")]
    pub vendored_files: usize,
    /// Attribution sites (resolved plus unresolved) in languages with no call
    /// extractor. Counted in the totals, excluded from both permille figures.
    #[serde(default, deserialize_with = "null_as_default")]
    pub call_blind_sites: usize,
    /// The headline's own counts: the sums over measured languages that
    /// `net_permille` and `gross_permille` are computed from, so a reader can
    /// reproduce them. `net = measured_resolved / (measured_resolved +
    /// measured_unresolved - measured_explained)`. Absent or null reads as 0
    /// on a row stored before they existed.
    #[serde(default, deserialize_with = "null_as_default")]
    pub measured_resolved_sites: usize,
    #[serde(default, deserialize_with = "null_as_default")]
    pub measured_unresolved_sites: usize,
    #[serde(default, deserialize_with = "null_as_default")]
    pub measured_explained_sites: usize,
    /// 9-class unresolved taxonomy breakdown across measured languages.
    #[serde(default)]
    pub taxonomy: UnresolvedTaxonomy,
}

impl ResolutionRate {
    pub fn d_norm(&self) -> Option<f64> {
        self.taxonomy.d_norm(self.measured_resolved_sites)
    }

    pub fn d_norm_permille(&self) -> Permille {
        self.taxonomy.d_norm_permille(self.measured_resolved_sites)
    }
}

/// An explicit `null` reads as the type's default, the same as an absent field.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Structural edges are not attributions.
///
/// `Contains`, `Defines` and `MemberOf` record where a symbol *lives*. No
/// resolution ladder ran for them, so counting them as resolved would mean a
/// repository's rate rose with its number of declarations. Liveness excludes
/// exactly this set for exactly this reason.
fn is_attribution(kind: EdgeKind) -> bool {
    !matches!(
        kind,
        EdgeKind::Contains | EdgeKind::Defines | EdgeKind::MemberOf
    )
}

/// The call one edge of a candidate fan-out belongs to; see [`fanout_site`].
pub(crate) type FanoutSite<'a> = (
    &'a str,
    &'a str,
    EdgeKind,
    &'a str,
    &'a str,
    Option<&'a (String, String)>,
    usize,
);

/// Which ambiguous site `edge` fans out from; `None` when the edge names one
/// target and so is its own site.
///
/// Read from the edge's content. The candidates of one site share a single
/// `Arc<Resolution>` when the resolver emits them, but not once they have been
/// through the store, so the address counted one call as many after a reload.
pub(crate) fn fanout_site<'a>(edge: &EdgeRef<'a>) -> Option<FanoutSite<'a>> {
    let (via, name, candidates) = match edge.resolution? {
        Resolution::AmbiguousGlobal { candidates, .. } => ("", "", candidates),
        Resolution::LanguageServerDispatch {
            candidates,
            server,
            server_version,
        }
        | Resolution::ScipDispatch {
            candidates,
            indexer: server,
            indexer_version: server_version,
        } => (server.as_str(), server_version.as_str(), candidates),
        Resolution::Dispatch {
            candidates,
            via_file,
            via_symbol,
        } => (via_file.as_str(), via_symbol.as_str(), candidates),
        _ => return None,
    };
    Some((
        edge.source_file,
        edge.source_symbol,
        edge.edge_kind,
        via,
        name,
        candidates.first(),
        candidates.len(),
    ))
}

/// Count *sites*, not edges.
///
/// One ambiguous call with N candidates fans out into N edges. Counting those N
/// as N resolutions would make a repository look better resolved the more
/// ambiguity it has, which inverts the number's meaning: an ambiguity is a
/// partial failure, not N successes. [`fanout_site`] says which edges are one.
///
/// A non-ambiguous edge is its own site and is counted directly.
fn resolved_sites_by_language<R: ResolutionView>(
    resolution: &R,
    language_of: &HashMap<&str, &str>,
) -> (usize, BTreeMap<String, usize>, usize) {
    let mut total = 0usize;
    let mut vendored = 0usize;
    let mut sites: LanguageTallies<'_, usize> = LanguageTallies::new(language_of);
    let mut seen_fanouts: HashSet<FanoutSite<'_>> = HashSet::new();

    for edge in resolution.edges_iter() {
        if !is_attribution(edge.edge_kind) {
            continue;
        }
        if let Some(resolution) = edge.resolution {
            if matches!(*resolution, Resolution::Unresolved { .. }) {
                // Recorded as an edge but not an attribution: the ladder ran
                // and bound nothing. The matching row is in `unresolved`, so
                // counting it here as well would double it.
                continue;
            }
        }
        if fanout_site(&edge).is_some_and(|site| !seen_fanouts.insert(site)) {
            continue;
        }
        total += 1;
        match sites.of(edge.source_file) {
            Some(count) => *count += 1,
            None => vendored += 1,
        }
    }
    (total, sites.into_map(), vendored)
}

/// One tally per language, found by file. Rows come in runs of one file, so the
/// last file asked for is remembered.
struct LanguageTallies<'a, T> {
    language_of: &'a HashMap<&'a str, &'a str>,
    /// The last file, and its language's place in `tallies` unless vendored.
    last: Option<(&'a str, Option<usize>)>,
    tallies: Vec<(&'a str, T)>,
}

impl<'a, T: Default> LanguageTallies<'a, T> {
    fn new(language_of: &'a HashMap<&'a str, &'a str>) -> Self {
        Self {
            language_of,
            last: None,
            tallies: Vec::new(),
        }
    }

    /// The tally `file` counts into, or `None` for a vendored file.
    fn of(&mut self, file: &'a str) -> Option<&mut T> {
        let place = match self.last {
            Some((last, place)) if std::ptr::eq(last, file) || last == file => place,
            _ => {
                let place = (!is_vendored_path(file)).then(|| {
                    let language = self.language_of.get(file).copied().unwrap_or("unknown");
                    let known = self.tallies.iter().position(|(name, _)| *name == language);
                    known.unwrap_or_else(|| {
                        self.tallies.push((language, T::default()));
                        self.tallies.len() - 1
                    })
                });
                self.last = Some((file, place));
                place
            }
        };
        place.map(|place| &mut self.tallies[place].1)
    }

    fn into_map(self) -> BTreeMap<String, T> {
        self.tallies
            .into_iter()
            .map(|(language, tally)| (language.to_string(), tally))
            .collect()
    }
}

/// Whether this miss has affirmative evidence that no edge was ever findable.
fn is_explained(row: &UnresolvedRef<'_>) -> bool {
    row.class.is_explained()
}

/// Whether a grammar (or notebook kernel) read the file, as opposed to prose
/// and data formats that attempt no attribution.
fn is_grammar_read(ext: &Extraction) -> bool {
    matches!(
        ext.engine,
        devmap_extract::model::ExtractionEngine::TreeSitter { .. }
            | devmap_extract::model::ExtractionEngine::Notebook { .. }
    )
}

/// The key `ext` is reported under. See [`devmap_extract::languages::report_language`].
fn reported(ext: &Extraction) -> &str {
    devmap_extract::languages::report_language(&ext.file_path, &ext.language)
}

/// Compute the rate over one generation's resolution.
pub fn resolution_rate(
    extractions: &[Extraction],
    resolution: &ResolutionResult,
) -> ResolutionRate {
    resolution_rate_view(extractions, resolution)
}

/// Compute the rate over any [`ResolutionView`].
pub fn resolution_rate_view<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
) -> ResolutionRate {
    resolution_rate_inner(extractions, resolution, None)
}

/// Compute the rate over one generation's resolution using a compact
/// [`devmap_resolve::UnresolvedAnalysisSummary`] instead of scanning
/// `resolution.unresolved`.
pub fn resolution_rate_with_summary(
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    unresolved_summary: &devmap_resolve::UnresolvedAnalysisSummary,
) -> ResolutionRate {
    resolution_rate_with_summary_view(extractions, resolution, unresolved_summary)
}

/// Generalized [`resolution_rate_with_summary`] over any [`ResolutionView`].
pub fn resolution_rate_with_summary_view<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
    unresolved_summary: &devmap_resolve::UnresolvedAnalysisSummary,
) -> ResolutionRate {
    resolution_rate_inner(extractions, resolution, Some(unresolved_summary))
}

fn resolution_rate_inner<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
    unresolved_summary: Option<&devmap_resolve::UnresolvedAnalysisSummary>,
) -> ResolutionRate {
    // Keyed by the language a file is written in, not the grammar that read
    // it: Metal is parsed by the C++ grammar and reported as Metal.
    let language_of: HashMap<&str, &str> = extractions
        .iter()
        .map(|ext| (ext.file_path.as_str(), reported(ext)))
        .collect();

    let (resolved_sites, resolved_by_language, vendored_resolved) =
        resolved_sites_by_language(resolution, &language_of);

    let mut unresolved_sites = 0usize;
    let mut explained_sites = 0usize;
    let mut vendored_unresolved = 0usize;
    // Unresolved sites, the explained ones among them, and their classes.
    let mut misses: LanguageTallies<'_, (usize, usize, UnresolvedTaxonomy)> =
        LanguageTallies::new(&language_of);
    if let Some(summary) = unresolved_summary {
        for (source_file, counts) in &summary.per_file_rates {
            unresolved_sites += counts.total;
            explained_sites += counts.explained;
            let Some((total, explained, taxonomy)) = misses.of(source_file) else {
                vendored_unresolved += counts.total;
                continue;
            };
            *total += counts.total;
            *explained += counts.explained;
            taxonomy.add_tier_counts(&counts.tiers);
        }
    } else {
        for row in resolution.unresolved_iter() {
            let is_explained = usize::from(is_explained(&row));
            unresolved_sites += 1;
            explained_sites += is_explained;
            let Some((total, explained, taxonomy)) = misses.of(row.source_file) else {
                vendored_unresolved += 1;
                continue;
            };
            *total += 1;
            *explained += is_explained;
            taxonomy.record_ref(row.class);
        }
    }
    let mut misses = misses.into_map();

    let mut by_language: BTreeMap<String, LanguageResolution> = BTreeMap::new();
    // Seeded from the corpus, not from the edges.
    //
    // A union of the two tallies alone omits precisely the row a reader is
    // looking for: a language that attributed nothing produces no edge and no
    // unresolved row, so it would simply not appear — and "silently absent" is
    // how a missing extractor looked before this work order existed.
    //
    // Restricted to languages a grammar actually read. Prose and data formats
    // attempt no attribution and never will; a row for every `.md` extension
    // would bury the source languages under noise, which is its own way of
    // hiding the answer.
    // One capability set per language key, unioned over the files reported
    // under it. See `Capabilities::union` for why the union is the honest
    // aggregate.
    let mut capabilities_by_language: std::collections::BTreeMap<
        String,
        devmap_extract::languages::Capabilities,
    > = std::collections::BTreeMap::new();
    for ext in extractions {
        let entry = capabilities_by_language
            .entry(reported(ext).to_string())
            .or_insert(devmap_extract::languages::Capabilities::NONE);
        *entry = entry.union(ext.capabilities());
    }

    let mut present: std::collections::BTreeSet<String> = extractions
        .iter()
        .filter(|ext| !is_vendored_path(&ext.file_path) && is_grammar_read(ext))
        .map(|ext| reported(ext).to_string())
        .collect();
    present.extend(resolved_by_language.keys().cloned());
    present.extend(misses.keys().cloned());

    for language in present {
        let resolved = resolved_by_language.get(&language).copied().unwrap_or(0);
        let (unresolved, explained, taxonomy) = misses.remove(&language).unwrap_or_default();
        // Asked of the extractions, not of the language string, so a notebook
        // row reports its kernel's capabilities rather than `NONE`. Falls back
        // to the registry for a language that appears only in the resolution
        // maps and has no extraction in this corpus.
        let capabilities = capabilities_by_language
            .get(&language)
            .copied()
            .unwrap_or_else(|| devmap_extract::languages::capabilities_for_language(&language));
        let extracts_calls = capabilities.contains(devmap_extract::languages::Capability::Calls);
        let blind_to: Vec<String> = capabilities
            .missing()
            .map(|capability| capability.label().to_string())
            .collect();
        by_language.insert(
            language,
            LanguageResolution {
                extracts_calls,
                blind_to,
                resolved_sites: resolved,
                unresolved_sites: unresolved,
                explained_sites: explained,
                taxonomy,
                gross_permille: extracts_calls
                    .then(|| permille(resolved, resolved + unresolved))
                    .flatten(),
                net_permille: extracts_calls
                    .then(|| permille(resolved, resolved + unresolved.saturating_sub(explained)))
                    .flatten(),
            },
        );
    }

    let vendored_files = extractions
        .iter()
        .filter(|ext| is_vendored_path(&ext.file_path) && is_grammar_read(ext))
        .count();

    // The headline is the sum of the measured rows, so it cannot disagree with
    // the breakdown beneath it.
    let (mut measured_resolved, mut measured_unresolved, mut measured_explained) = (0, 0, 0);
    let mut call_blind_sites = 0usize;
    let mut corpus_taxonomy = UnresolvedTaxonomy::default();
    for row in by_language.values() {
        if row.extracts_calls {
            measured_resolved += row.resolved_sites;
            measured_unresolved += row.unresolved_sites;
            measured_explained += row.explained_sites;
            corpus_taxonomy.builtin += row.taxonomy.builtin;
            corpus_taxonomy.host_global += row.taxonomy.host_global;
            corpus_taxonomy.local_binding += row.taxonomy.local_binding;
            corpus_taxonomy.external += row.taxonomy.external;
            corpus_taxonomy.uninferred_receiver += row.taxonomy.uninferred_receiver;
            corpus_taxonomy.unresolved_member += row.taxonomy.unresolved_member;
            corpus_taxonomy.no_namesake += row.taxonomy.no_namesake;
            corpus_taxonomy.module_path += row.taxonomy.module_path;
            corpus_taxonomy.unresolved += row.taxonomy.unresolved;
        } else {
            call_blind_sites += row.resolved_sites + row.unresolved_sites;
        }
    }

    ResolutionRate {
        resolved_sites,
        unresolved_sites,
        explained_sites,
        gross_permille: permille(measured_resolved, measured_resolved + measured_unresolved),
        net_permille: permille(
            measured_resolved,
            measured_resolved + measured_unresolved.saturating_sub(measured_explained),
        ),
        by_language,
        vendored_sites: vendored_resolved + vendored_unresolved,
        vendored_files,
        call_blind_sites,
        measured_resolved_sites: measured_resolved,
        measured_unresolved_sites: measured_unresolved,
        measured_explained_sites: measured_explained,
        taxonomy: corpus_taxonomy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three cases a sentinel would confuse.
    #[test]
    fn an_unattempted_rate_is_none_not_zero_and_not_perfect() {
        assert_eq!(permille(0, 0), None, "nothing attempted");
        assert_eq!(permille(0, 5), Some(0), "attempted five, bound none");
        assert_eq!(permille(5, 5), Some(1000), "bound everything");
    }

    /// One site short of perfect must not round to perfect.
    #[test]
    fn the_rate_rounds_toward_zero() {
        assert_eq!(permille(39_999, 40_000), Some(999));
        assert_eq!(permille(1, 3), Some(333));
    }

    /// Structural edges are not attributions and must not inflate the rate.
    #[test]
    fn structural_edge_kinds_are_excluded() {
        assert!(!is_attribution(EdgeKind::Contains));
        assert!(!is_attribution(EdgeKind::Defines));
        assert!(!is_attribution(EdgeKind::MemberOf));
        assert!(is_attribution(EdgeKind::Calls));
        assert!(is_attribution(EdgeKind::Imports));
        assert!(is_attribution(EdgeKind::References));
    }

    #[test]
    fn test_unresolved_taxonomy_and_d_norm() {
        let mut tax = UnresolvedTaxonomy::default();
        tax.record(&UnresolvedClass::Builtin); // 1
        tax.record(&UnresolvedClass::HostGlobal {
            environment: "web".into(),
        }); // 1
        tax.record(&UnresolvedClass::LocalBinding); // 1
        tax.record(&UnresolvedClass::External {
            module: "fmt".into(),
        }); // 1
        tax.record(&UnresolvedClass::NoNamesake); // 1
        tax.record(&UnresolvedClass::UninferredReceiver); // 1
        tax.record(&UnresolvedClass::UnresolvedMember); // 1
        tax.record(&UnresolvedClass::ModulePath); // 1
        tax.record(&UnresolvedClass::Unresolved); // 1

        assert_eq!(tax.total(), 9);

        // Resolved sites = 10
        // Total calls = 10 + 9 = 19
        // Exclusions: NoNamesake (1) + Builtin (1) + HostGlobal (1) + External (1) + LocalBinding (1) = 5
        // Denominator = 19 - 5 = 14
        // Numerator = Unresolved (1) + ModulePath (1) = 2
        // D_norm = 2 / 14 = 1 / 7 approx 0.142857
        let d_norm = tax.d_norm(10).expect("calculated d_norm");
        assert!((d_norm - (2.0 / 14.0)).abs() < 1e-6);
        assert_eq!(tax.d_norm_permille(10), Some(142));
    }

    /// Edges reloaded from the store no longer share one allocation per site.
    #[test]
    fn a_fan_out_is_one_site_whether_or_not_its_edges_share_an_allocation() {
        use devmap_resolve::model::ResolvedEdge;
        use std::sync::Arc;
        let dispatch = || Resolution::Dispatch {
            candidates: vec![
                ("a.go".to_string(), "A.Run".to_string()),
                ("b.go".to_string(), "B.Run".to_string()),
            ]
            .into(),
            via_file: "i.go".to_string(),
            via_symbol: "Runner.Run".to_string(),
        };
        let edge = |caller: &str, file: &str, symbol: &str, resolution: Arc<Resolution>| {
            ResolvedEdge::resolved(
                "m.go".to_string(),
                file.to_string(),
                caller.to_string(),
                symbol.to_string(),
                EdgeKind::Calls,
                resolution,
                None,
            )
        };
        let rate = |edges| {
            let resolution = ResolutionResult {
                edges,
                unresolved: Vec::new(),
                receiver_types: BTreeMap::new(),
                reexport_chains: BTreeMap::new(),
            };
            resolution_rate(&[], &resolution).resolved_sites
        };
        let one = Arc::new(dispatch());
        let shared = vec![
            edge("main", "a.go", "A.Run", Arc::clone(&one)),
            edge("main", "b.go", "B.Run", one),
        ];
        let mut reloaded = vec![
            edge("main", "a.go", "A.Run", Arc::new(dispatch())),
            edge("main", "b.go", "B.Run", Arc::new(dispatch())),
        ];
        assert_eq!(rate(shared), 1);
        assert_eq!(rate(reloaded.clone()), 1);
        reloaded.push(edge("other", "a.go", "A.Run", Arc::new(dispatch())));
        assert_eq!(rate(reloaded), 2, "a second caller is a second site");
    }
}
