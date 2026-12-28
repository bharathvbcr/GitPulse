//! What a generation could not read, kept as an inventory rather than a count.
//!
//! Three kinds of hole, one table. A file discovery refused never reached an
//! extractor at all; a file a grammar was wanted for and did not read left a
//! `File` node and nothing else; a file recovered by line pattern left names
//! and spans but no calls. All three cap the dead-code pass below the confident
//! tier, and until now all three were reported as bare numbers — "2 file(s)
//! failed to parse, 1 recovered by pattern, 1 refused by discovery" — with
//! nothing anywhere naming a path. On this repository that one refusal is a
//! 30.6 MB vendored `parser.c` against a 1 MiB ceiling, which is the correct
//! verdict; the gap was that nothing said so, and an operator could not tell a
//! correct refusal from a broken one without opening the database by hand.
//!
//! The refusal half also has to be *maintained*, not merely reported: the
//! daemon's incremental drain never re-walks discovery, so it carries the
//! previous generation's verdicts forward. A count cannot be maintained — see
//! `schema::COVERAGE_GAPS_TABLE` for what carrying one instead cost.

use std::collections::BTreeMap;

use devmap_analyze::ExtractionGap;
use devmap_extract::model::DiscoveryReport;
use devmap_extract::ProjectManifests;
use serde::{Deserialize, Serialize};

/// The stored `gap` value for a path discovery refused before extraction.
///
/// Also the label of a project manifest the resolver could not read, which is
/// the same hole met by the build's other walk of the tree: see
/// [`refusal_inventory`].
///
/// Not an [`ExtractionGap`] variant: those two are decided by looking at an
/// `Extraction`, and a refused path has none. Kept in the same table because
/// the question a consumer asks is one question — what did this generation not
/// read — and because `status` reports the three side by side.
pub const GAP_DISCOVERY_REFUSED: &str = "discovery_refused";

/// The stored `gap` value for a source file discovery skipped for exceeding
/// `MAX_SOURCE_BYTES`.
///
/// Its own label, not `discovery_refused`, because the two are read
/// differently: a refusal is coverage loss everywhere and is counted into
/// `discovery_refused_files`, while an over-limit file is a policy skip that is
/// always *listed* and caps the dead-code pass only when it could hold calls
/// (`DiscoveryCoverage::charged_over_limit`). Folding it into either neighbour
/// was tried: as a refusal it left every repository with a vendored blob
/// permanently `partial`; as an ordinary skip it vanished, and `status` called
/// a tree whose 1.7 MB caller was never read fresh.
pub const GAP_OVER_LIMIT: &str = "over_limit";

/// The stored `gap` value for a source file or directory discovery skipped by
/// index policy (`PathPolicy`), naming the active rule.
pub const GAP_EXCLUDED_BY_POLICY: &str = "excluded_by_policy";

/// The stored `gap` value for a resolution budget that was exceeded and
/// degraded some candidate lists instead of refusing the build.
///
/// Unlike every other kind, the `path` is not a file: it is `resolve:<budget>`,
/// one row per exceeded budget, and the reason says what was capped and by how
/// much (`ResolutionBudgetGap::describe`). Rewritten from the resolution on every
/// write — never carried forward, because resolution covers the whole tree each
/// time and a stale row would claim a cap the current graph does not have.
pub const GAP_RESOLUTION_BUDGET: &str = "resolution_budget";

/// A manifest the resolver read that discovery never admitted (a workspace
/// member's `package.json` behind an ignore rule), with the identity of its
/// bytes as the reason.
///
/// Not a coverage gap and not one of [`CoverageGaps::labels`]: nothing is
/// missing from the graph. It is stored beside the discovery inventory because
/// it answers the same question, "is the stored generation still this tree",
/// for an input no file hash covers. [`DiscoveryInventory`] reads it back.
pub const GAP_UNINDEXED_MANIFEST: &str = "unindexed_manifest";

/// Most paths of one kind that a status answer carries.
///
/// A sample, and every surface that renders it carries the true total beside
/// it. `Store::DEGRADED_SAMPLE` is 5 for quarantined paths, which is a queue an
/// operator drains; this is a corpus inventory that is read once and acted on,
/// so it is wider.
pub const COVERAGE_GAP_SAMPLE: usize = 50;

/// One path a generation could not read, and the verdict that says why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryRefusal {
    pub path: String,
    /// `DiscoverySkipReason`'s own `Display`, which is the one wording the cold
    /// walk and the drain share.
    pub reason: String,
}

/// One row of a coverage-gap listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageGapRow {
    pub path: String,
    pub reason: String,
}

/// One partial-parse row with what the generation recorded about its file:
/// the grammar key it was extracted under and the hash of the bytes it parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialParseGap {
    pub path: String,
    pub reason: String,
    pub language: String,
    pub content_hash: u64,
}

/// A capped listing and the total it was drawn from.
///
/// Never just the rows: a list that stops at fifty and does not say so reads
/// exactly like a corpus with fifty holes in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverageGapSample {
    /// Every row of this kind in the generation.
    pub total: usize,
    /// At most [`COVERAGE_GAP_SAMPLE`] of them, by path; `partial_parse` rows
    /// are the exception, listed charged first and by bytes lost, so the cap
    /// drops the harmless ones.
    pub shown: Vec<CoverageGapRow>,
}

impl CoverageGapSample {
    pub fn truncated(&self) -> bool {
        self.shown.len() < self.total
    }
}

/// What a generation could not read, in the six kinds it can fail to.
///
/// The last three are not failures at all, which is exactly why they were
/// invisible until W0.2: a `.cfm` or a `.tf` parses `Clean` and this build has
/// no extractor for its calls or its imports, so the file sailed past every
/// check that looks for something going wrong. `not_parsed` is the same shape
/// arrived at from the other side — the extractor declined before any grammar
/// ran, so there is no failure to find and nothing to report unless the
/// decision itself is reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverageGaps {
    pub discovery_refused: CoverageGapSample,
    pub parse_failed: CoverageGapSample,
    pub pattern_recovered: CoverageGapSample,
    /// A grammar read the file and no call extractor exists for its language.
    pub call_blind: CoverageGapSample,
    /// A grammar read the file and no import extractor exists for its language.
    pub import_blind: CoverageGapSample,
    /// The extractor declined to parse the file — a minified bundle.
    pub not_parsed: CoverageGapSample,
    /// Discovery skipped the file for exceeding the source size limit.
    pub over_limit: CoverageGapSample,
    /// Discovery skipped the path or directory by index policy (`PathPolicy`).
    pub excluded_by_policy: CoverageGapSample,
    /// A grammar read the file and its tree holds `ERROR`/`MISSING` nodes;
    /// each row names the byte ranges lost.
    pub partial_parse: CoverageGapSample,
    /// A resolution budget was exceeded and degraded candidate lists; each row
    /// names the budget and what was capped.
    pub resolution_budget: CoverageGapSample,
}

impl CoverageGaps {
    /// The sample for one stored `gap` label, or `None` for a label this
    /// binary does not know.
    ///
    /// Named rather than matched inline so a label added to the table stops
    /// compiling in one place instead of silently landing nowhere.
    pub(crate) fn slot(&mut self, gap: &str) -> Option<&mut CoverageGapSample> {
        if gap == GAP_DISCOVERY_REFUSED {
            Some(&mut self.discovery_refused)
        } else if gap == ExtractionGap::ParseFailed.label() {
            Some(&mut self.parse_failed)
        } else if gap == ExtractionGap::PatternRecovered.label() {
            Some(&mut self.pattern_recovered)
        } else if gap == ExtractionGap::CallBlind.label() {
            Some(&mut self.call_blind)
        } else if gap == ExtractionGap::ImportBlind.label() {
            Some(&mut self.import_blind)
        } else if gap == ExtractionGap::NotParsed.label() {
            Some(&mut self.not_parsed)
        } else if gap == GAP_OVER_LIMIT {
            Some(&mut self.over_limit)
        } else if gap == GAP_EXCLUDED_BY_POLICY {
            Some(&mut self.excluded_by_policy)
        } else if gap == ExtractionGap::PartialParse.label() {
            Some(&mut self.partial_parse)
        } else if gap == GAP_RESOLUTION_BUDGET {
            Some(&mut self.resolution_budget)
        } else {
            None
        }
    }

    /// The labels a reader asks for, in the order `status` reports them.
    ///
    /// The write side stores whatever `ExtractionGap::label()` returns, and
    /// this list is the read side. A label present in one and absent from the
    /// other is a row written to the database on every build and never read
    /// back — which is what happened to `call_blind` and `import_blind` between
    /// their introduction and this line.
    pub(crate) fn labels() -> [&'static str; 10] {
        [
            GAP_DISCOVERY_REFUSED,
            ExtractionGap::ParseFailed.label(),
            ExtractionGap::PatternRecovered.label(),
            ExtractionGap::CallBlind.label(),
            ExtractionGap::ImportBlind.label(),
            ExtractionGap::NotParsed.label(),
            GAP_OVER_LIMIT,
            GAP_EXCLUDED_BY_POLICY,
            ExtractionGap::PartialParse.label(),
            GAP_RESOLUTION_BUDGET,
        ]
    }
}

/// One path entry in a serialized [`CoverageGapCategorySummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageGapPathEntry {
    pub path: String,
    pub reason: String,
}

/// One path entry in [`CoverageGapSummary::over_limit`], carrying the parsed
/// file size and limit beside the stored reason.
///
/// `bytes` and `limit` serialize as `null` when the stored wording does not
/// parse, never as an invented zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverLimitGapEntry {
    pub path: String,
    pub reason: String,
    pub bytes: Option<u64>,
    pub limit: Option<u64>,
}

/// One coverage-gap category in wire form: total count, shown count, truncation
/// flag, and the sampled path entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageGapCategorySummary<T = CoverageGapPathEntry> {
    pub total: usize,
    pub shown: usize,
    pub truncated: bool,
    pub paths: Vec<T>,
}

impl<T> Default for CoverageGapCategorySummary<T> {
    fn default() -> Self {
        Self {
            total: 0,
            shown: 0,
            truncated: false,
            paths: Vec::new(),
        }
    }
}

impl<T> CoverageGapCategorySummary<T> {
    /// Counts only: drop the sampled paths, keeping `total`, with `shown: 0`
    /// and `truncated` set whenever any path was left out (`status --summary`).
    pub fn counts_only(self) -> Self {
        Self {
            total: self.total,
            shown: 0,
            truncated: self.total > 0,
            paths: Vec::new(),
        }
    }
}

impl CoverageGapCategorySummary<CoverageGapPathEntry> {
    pub fn from_sample(gap: &CoverageGapSample) -> Self {
        Self {
            total: gap.total,
            shown: gap.shown.len(),
            truncated: gap.truncated(),
            paths: gap
                .shown
                .iter()
                .map(|row| CoverageGapPathEntry {
                    path: row.path.clone(),
                    reason: row.reason.clone(),
                })
                .collect(),
        }
    }
}

impl CoverageGapCategorySummary<OverLimitGapEntry> {
    pub fn from_over_limit_sample(gap: &CoverageGapSample) -> Self {
        Self {
            total: gap.total,
            shown: gap.shown.len(),
            truncated: gap.truncated(),
            paths: gap
                .shown
                .iter()
                .map(|row| {
                    let sizes =
                        devmap_extract::model::DiscoverySkipReason::parse_over_limit(&row.reason);
                    OverLimitGapEntry {
                        path: row.path.clone(),
                        reason: row.reason.clone(),
                        bytes: sizes.map(|(bytes, _)| bytes),
                        limit: sizes.map(|(_, limit)| limit),
                    }
                })
                .collect(),
        }
    }
}

/// Canonical wire representation of all ten coverage-gap categories in
/// [`crate::StoreStatus`].
///
/// One owner shared by `devmap-serve`, `devmap-cli`, and embedded readers
/// (GitPulse): adding a category here exposes it across every status surface
/// without hand-maintained JSON builders.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageGapSummary {
    pub discovery_refused: CoverageGapCategorySummary,
    pub parse_failed: CoverageGapCategorySummary,
    pub pattern_recovered: CoverageGapCategorySummary,
    pub call_blind: CoverageGapCategorySummary,
    pub import_blind: CoverageGapCategorySummary,
    pub not_parsed: CoverageGapCategorySummary,
    pub partial_parse: CoverageGapCategorySummary,
    pub resolution_budget: CoverageGapCategorySummary,
    pub over_limit: CoverageGapCategorySummary<OverLimitGapEntry>,
    pub excluded_by_policy: CoverageGapCategorySummary,
}

impl CoverageGapSummary {
    pub fn from_gaps(gaps: &CoverageGaps) -> Self {
        Self {
            discovery_refused: CoverageGapCategorySummary::from_sample(&gaps.discovery_refused),
            parse_failed: CoverageGapCategorySummary::from_sample(&gaps.parse_failed),
            pattern_recovered: CoverageGapCategorySummary::from_sample(&gaps.pattern_recovered),
            call_blind: CoverageGapCategorySummary::from_sample(&gaps.call_blind),
            import_blind: CoverageGapCategorySummary::from_sample(&gaps.import_blind),
            not_parsed: CoverageGapCategorySummary::from_sample(&gaps.not_parsed),
            partial_parse: CoverageGapCategorySummary::from_sample(&gaps.partial_parse),
            resolution_budget: CoverageGapCategorySummary::from_sample(&gaps.resolution_budget),
            over_limit: CoverageGapCategorySummary::from_over_limit_sample(&gaps.over_limit),
            excluded_by_policy: CoverageGapCategorySummary::from_sample(&gaps.excluded_by_policy),
        }
    }

    pub fn from_store_status(status: &crate::StoreStatus) -> Self {
        Self::from_gaps(&status.coverage_gaps)
    }

    /// Every category reduced to its counts ([`CoverageGapCategorySummary::counts_only`]).
    pub fn counts_only(self) -> Self {
        Self {
            discovery_refused: self.discovery_refused.counts_only(),
            parse_failed: self.parse_failed.counts_only(),
            pattern_recovered: self.pattern_recovered.counts_only(),
            call_blind: self.call_blind.counts_only(),
            import_blind: self.import_blind.counts_only(),
            not_parsed: self.not_parsed.counts_only(),
            partial_parse: self.partial_parse.counts_only(),
            resolution_budget: self.resolution_budget.counts_only(),
            over_limit: self.over_limit.counts_only(),
            excluded_by_policy: self.excluded_by_policy.counts_only(),
        }
    }
}

/// The refusal inventory a cold walk's report establishes.
///
/// `DiscoveryReport::refusals` decides *which* skips are coverage loss — the
/// one owner of that line — and this only puts them in the shape the store
/// persists, so the walk and the inventory cannot disagree about what a
/// refusal is. The reason is rendered through `Display` rather than `Debug`
/// because that is the wording the drain already logs and `devmap build`
/// already prints.
pub fn discovery_refusals(report: &DiscoveryReport) -> Vec<DiscoveryRefusal> {
    report
        .refusals()
        .map(|(path, reason)| DiscoveryRefusal {
            path: path.clone(),
            reason: reason.to_string(),
        })
        .collect()
}

/// The whole refusal inventory for one tree: what discovery refused, and the
/// project manifests the resolver reads beside source that could not be read.
///
/// One owner, because the inventory is *compared* as well as written: `status`
/// and the warm paths of `build` and the drain each decide "still current" by
/// testing the tree's inventory against the stored one. Every one of them must
/// compute it the same way, or a manifest refusal reads as permanent drift to
/// the sites that leave it out and as no change to the ones that include it.
///
/// A manifest is a file this indexer was meant to read and could not, which is
/// the definition [`DiscoverySkipReason::is_refusal`] draws, and it caps the
/// dead-code pass for the same reason: a `go.mod` or `tsconfig.json` that was
/// never read takes its module mapping with it, so the imports that resolved
/// through it — and the callers they carried — are absent from the graph.
///
/// Sorted by path, which is the order the store reads the rows back in, and
/// deduplicated by path with discovery's verdict standing: a root `go.mod` both
/// passes refuse is one row.
///
/// [`DiscoverySkipReason::is_refusal`]: devmap_extract::model::DiscoverySkipReason::is_refusal
pub fn refusal_inventory(
    report: &DiscoveryReport,
    manifests: &ProjectManifests,
) -> Vec<DiscoveryRefusal> {
    let mut inventory: BTreeMap<String, String> = discovery_refusals(report)
        .into_iter()
        .map(|refusal| (refusal.path, refusal.reason))
        .collect();
    add_manifest_refusals(&mut inventory, manifests);
    inventory
        .into_iter()
        .map(|(path, reason)| DiscoveryRefusal { path, reason })
        .collect()
}

/// The over-limit inventory a walk's report establishes: one row per source
/// file skipped for size, by path, worded by `DiscoverySkipReason`'s own
/// `Display` so [`DiscoverySkipReason::parse_over_limit`] can read the numbers
/// back.
///
/// [`DiscoverySkipReason::parse_over_limit`]: devmap_extract::model::DiscoverySkipReason::parse_over_limit
pub fn over_limit_inventory(report: &DiscoveryReport) -> Vec<DiscoveryRefusal> {
    let rows: BTreeMap<&str, String> = report
        .skipped_paths
        .iter()
        .filter(|(_, reason)| reason.over_limit().is_some())
        .map(|(path, reason)| (path.as_str(), reason.to_string()))
        .collect();
    rows.into_iter()
        .map(|(path, reason)| DiscoveryRefusal {
            path: path.to_string(),
            reason,
        })
        .collect()
}

/// The policy-excluded inventory a walk's report establishes: one row per
/// path or pruned directory skipped by [`devmap_extract::PathPolicy`], by path,
/// naming the rule (`ExcludedByPolicy { rule }`).
pub fn excluded_by_policy_inventory(report: &DiscoveryReport) -> Vec<DiscoveryRefusal> {
    let rows: BTreeMap<&str, String> = report
        .skipped_paths
        .iter()
        .filter(|(_, reason)| reason.excluded_by_policy().is_some())
        .map(|(path, reason)| (path.as_str(), reason.to_string()))
        .collect();
    rows.into_iter()
        .map(|(path, reason)| DiscoveryRefusal {
            path: path.to_string(),
            reason,
        })
        .collect()
}

/// One row per manifest or TypeScript config read past an ignore rule, by path,
/// with the identity of the bytes it read as the reason.
///
/// Discovery never admits such a file, so the generation's file hashes cannot
/// say whether it changed, and the package fingerprint holds a member's name
/// and directory but not the `main` or `exports` the resolver binds through.
pub fn unindexed_manifest_inventory(manifests: &ProjectManifests) -> Vec<DiscoveryRefusal> {
    let rows: BTreeMap<&str, u64> = manifests
        .unindexed_manifests
        .iter()
        .map(|(path, identity)| (path.as_str(), *identity))
        .collect();
    rows.into_iter()
        .map(|(path, identity)| DiscoveryRefusal {
            path: path.to_string(),
            reason: format!("content {identity:016x}"),
        })
        .collect()
}

/// Everything a walk of the tree established that the graph cannot show: what
/// discovery and the manifest pass refused, and what discovery skipped for
/// size.
///
/// The unit every "is the stored generation still this tree" check compares.
/// Comparing only the refusals is what let a file that crossed the size limit
/// leave `status` fresh — the hashes lost a path, nothing else noticed — and
/// every one of those checks (`status`, the build's warm path, the drain's two
/// restamp paths) must compare the same thing, so they compare this.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryInventory {
    /// [`refusal_inventory`]'s rows, stored under [`GAP_DISCOVERY_REFUSED`].
    pub refusals: Vec<DiscoveryRefusal>,
    /// [`over_limit_inventory`]'s rows, stored under [`GAP_OVER_LIMIT`].
    pub over_limit: Vec<DiscoveryRefusal>,
    /// [`unindexed_manifest_inventory`]'s rows, stored under
    /// [`GAP_UNINDEXED_MANIFEST`].
    pub unindexed_manifests: Vec<DiscoveryRefusal>,
}

impl DiscoveryInventory {
    /// The inventory one walk of the tree establishes.
    pub fn of(report: &DiscoveryReport, manifests: &ProjectManifests) -> Self {
        Self {
            refusals: refusal_inventory(report, manifests),
            over_limit: over_limit_inventory(report),
            unindexed_manifests: unindexed_manifest_inventory(manifests),
        }
    }

    /// The over-limit rows as the analysis records them, numbers included.
    ///
    /// A row whose wording does not parse is still listed — its path is the
    /// fact that matters — with zero bytes and limit, which no real verdict
    /// produces; `discovery_inventory_rows_parse` pins that the rows this
    /// crate writes always parse.
    pub fn over_limit_files(&self) -> Vec<devmap_analyze::OverLimitFile> {
        self.over_limit
            .iter()
            .map(|row| {
                let (bytes, limit) =
                    devmap_extract::model::DiscoverySkipReason::parse_over_limit(&row.reason)
                        .unwrap_or((0, 0));
                devmap_analyze::OverLimitFile {
                    path: row.path.clone(),
                    bytes,
                    limit,
                }
            })
            .collect()
    }

    /// What the analysis is charged with: the refusal count, and the
    /// over-limit files for liveness to scope by language.
    pub fn coverage(&self) -> devmap_analyze::DiscoveryCoverage {
        devmap_analyze::DiscoveryCoverage::refused(self.refusals.len())
            .with_over_limit(self.over_limit_files())
    }
}

/// Add the manifest pass's refusals to an inventory by path, leaving any
/// verdict already in it standing.
///
/// The half of [`refusal_inventory`] the incremental drain needs on its own: it
/// has no discovery report to start from, only the previous generation's rows
/// carried forward and the batch it re-read.
pub fn add_manifest_refusals(
    inventory: &mut BTreeMap<String, String>,
    manifests: &ProjectManifests,
) {
    for (path, reason) in &manifests.refusals {
        if reason.is_refusal() {
            inventory
                .entry(path.clone())
                .or_insert_with(|| reason.to_string());
        }
    }
}

#[cfg(test)]
mod write_read_symmetry {
    use super::*;

    /// Every gap the writer can store has a slot the reader can put it in.
    ///
    /// The store writes `ExtractionGap::label()` for whatever the analyzer
    /// produced, and `slot()` matches a fixed list. When W0.2 added `CallBlind`
    /// and `ImportBlind`, the write side picked them up for free — `label()` is
    /// one owner — and the read side did not, so both kinds were persisted on
    /// every build and silently discarded on every read. Nothing failed; the
    /// counts were simply always zero.
    ///
    /// Derived from `ExtractionGap::ALL` rather than restating the list, so a
    /// sixth kind cannot be added without this failing.
    #[test]
    fn every_stored_gap_label_has_a_read_slot() {
        let mut gaps = CoverageGaps::default();
        for gap in ExtractionGap::ALL {
            assert!(
                gaps.slot(gap.label()).is_some(),
                "`{}` is written by the store and has no read slot, so every \
                 row of that kind is discarded on read",
                gap.label()
            );
        }
    }

    /// The store-level kinds are not in `ExtractionGap::ALL` — they are not
    /// analyzer gaps, the store writes them from its own inventories and from the
    /// resolution — so the test above cannot see them. Each needs its slot named
    /// here, or a fourth store-level kind could be written on every build and
    /// discarded on every read, which is what that test exists to prevent.
    #[test]
    fn every_store_level_gap_label_has_a_read_slot() {
        let mut gaps = CoverageGaps::default();
        for label in [
            GAP_DISCOVERY_REFUSED,
            GAP_OVER_LIMIT,
            GAP_EXCLUDED_BY_POLICY,
            GAP_RESOLUTION_BUDGET,
        ] {
            assert!(
                gaps.slot(label).is_some(),
                "`{label}` is written by the store and has no read slot"
            );
            assert!(
                CoverageGaps::labels().contains(&label),
                "`{label}` is not in the labels `status` reports"
            );
        }
    }

    /// And the reverse: every label a reader asks for is one a writer produces.
    ///
    /// A slot nothing can fill is a permanently-empty field, which is the
    /// shape W2.4 spent a work order removing two of.
    #[test]
    fn every_read_label_is_one_a_writer_can_produce() {
        let writable: Vec<&str> = ExtractionGap::ALL
            .iter()
            .map(|gap| gap.label())
            .chain([
                GAP_DISCOVERY_REFUSED,
                GAP_OVER_LIMIT,
                GAP_EXCLUDED_BY_POLICY,
                GAP_RESOLUTION_BUDGET,
            ])
            .collect();
        for label in CoverageGaps::labels() {
            assert!(
                writable.contains(&label),
                "`{label}` is read back and nothing writes it"
            );
        }
    }

    /// An unknown label is refused rather than silently folded into a
    /// neighbouring slot.
    #[test]
    fn an_unknown_gap_label_has_no_slot() {
        let mut gaps = CoverageGaps::default();
        assert!(gaps.slot("not_a_gap_kind").is_none());
    }
}

#[cfg(test)]
mod refusal_inventory_rules {
    use super::*;
    use devmap_extract::model::DiscoverySkipReason;

    fn unreadable(reason: &str) -> DiscoverySkipReason {
        DiscoverySkipReason::Unreadable {
            reason: reason.to_string(),
        }
    }

    fn manifests(refusals: Vec<(&str, DiscoverySkipReason)>) -> ProjectManifests {
        ProjectManifests {
            examined: refusals.iter().map(|(path, _)| path.to_string()).collect(),
            refusals: refusals
                .into_iter()
                .map(|(path, reason)| (path.to_string(), reason))
                .collect(),
            ..Default::default()
        }
    }

    /// The inventory is compared as well as written, so its shape is part of
    /// its meaning: one row per path, by path, discovery's verdict standing,
    /// and nothing that is not coverage loss.
    #[test]
    fn one_row_per_path_in_path_order_with_discovery_standing() {
        let report = DiscoveryReport {
            yielded_paths: vec!["a.py".into()],
            skipped_paths: vec![
                ("z.py".into(), unreadable("discovery said z")),
                ("go.mod".into(), unreadable("discovery said go.mod")),
                ("README.md".into(), DiscoverySkipReason::NonSource),
            ],
        };
        let manifests = manifests(vec![
            ("go.mod", unreadable("manifest said go.mod")),
            (
                "node_modules/b/tsconfig.json",
                unreadable("manifest said b"),
            ),
            // Never produced today, and refused here if it ever is: a skip that
            // is not coverage loss must not become a row because the manifest
            // pass, rather than discovery, met it.
            (
                "huge/tsconfig.json",
                DiscoverySkipReason::Oversized { bytes: 2, limit: 1 },
            ),
        ]);
        let inventory = refusal_inventory(&report, &manifests);
        assert_eq!(
            inventory
                .iter()
                .map(|row| (row.path.as_str(), row.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("go.mod", "unreadable: discovery said go.mod"),
                (
                    "node_modules/b/tsconfig.json",
                    "unreadable: manifest said b"
                ),
                ("z.py", "unreadable: discovery said z"),
            ]
        );
    }

    /// Order-independent: the same facts in any order are the same inventory,
    /// or the warm paths that compare it would see drift that is not there.
    #[test]
    fn the_inventory_does_not_depend_on_the_order_facts_arrive_in() {
        let skipped = vec![
            ("b.py".to_string(), unreadable("b")),
            ("a.py".to_string(), unreadable("a")),
        ];
        let mut reversed = skipped.clone();
        reversed.reverse();
        let manifest_rows = vec![("m/go.mod", unreadable("m")), ("c/go.mod", unreadable("c"))];
        let mut manifest_reversed = manifest_rows.clone();
        manifest_reversed.reverse();
        let one = refusal_inventory(
            &DiscoveryReport {
                skipped_paths: skipped,
                ..Default::default()
            },
            &manifests(manifest_rows),
        );
        let two = refusal_inventory(
            &DiscoveryReport {
                skipped_paths: reversed,
                ..Default::default()
            },
            &manifests(manifest_reversed),
        );
        assert_eq!(one, two);
        assert!(one.windows(2).all(|pair| pair[0].path < pair[1].path));
    }

    /// Over-limit files are their own inventory: never refusals, always
    /// listed, and their numbers survive the trip through the stored wording.
    #[test]
    fn discovery_inventory_rows_parse() {
        let report = DiscoveryReport {
            yielded_paths: vec!["lib.py".into()],
            skipped_paths: vec![
                (
                    "gen.py".into(),
                    DiscoverySkipReason::Oversized {
                        bytes: 1_708_958,
                        limit: 1_048_576,
                    },
                ),
                ("z.py".into(), unreadable("z")),
                ("README.md".into(), DiscoverySkipReason::NonSource),
            ],
        };
        let inventory = DiscoveryInventory::of(&report, &ProjectManifests::default());
        assert_eq!(
            inventory
                .refusals
                .iter()
                .map(|row| row.path.as_str())
                .collect::<Vec<_>>(),
            vec!["z.py"],
            "an over-limit file is not a refusal"
        );
        assert_eq!(
            inventory.over_limit_files(),
            vec![devmap_analyze::OverLimitFile {
                path: "gen.py".into(),
                bytes: 1_708_958,
                limit: 1_048_576,
            }]
        );
        let coverage = inventory.coverage();
        assert_eq!(coverage.refused_files(), Some(1));
        assert_eq!(
            coverage.charged_over_limit().collect::<Vec<_>>(),
            vec![("gen.py", "python")],
            "a Python file can hold calls, so it is charged"
        );
    }

    /// The drain's half adds without overriding what the batch decided.
    #[test]
    fn adding_manifest_refusals_never_overrides_a_verdict_already_held() {
        let mut inventory: BTreeMap<String, String> =
            [("go.mod".to_string(), "unreadable: batch".to_string())].into();
        add_manifest_refusals(
            &mut inventory,
            &manifests(vec![
                ("go.mod", unreadable("manifest")),
                ("x/go.mod", unreadable("x")),
            ]),
        );
        assert_eq!(inventory["go.mod"], "unreadable: batch");
        assert_eq!(inventory["x/go.mod"], "unreadable: x");
    }

    #[test]
    fn coverage_gap_summary_serializes_all_ten_categories_and_over_limit_sizes() {
        let sample = |path: &str, reason: &str, total: usize| CoverageGapSample {
            total,
            shown: vec![CoverageGapRow {
                path: path.into(),
                reason: reason.into(),
            }],
        };
        let gaps = CoverageGaps {
            discovery_refused: sample("secret.py", "unreadable: denied", 1),
            parse_failed: sample("broken.rs", "syntax error", 2),
            pattern_recovered: sample("legacy.py", "fallback scan", 1),
            call_blind: sample("infra.tf", "no call extractor", 1),
            import_blind: sample("page.cfm", "no import extractor", 1),
            not_parsed: sample("bundle.min.js", "minified", 1),
            partial_parse: sample("partial.ts", "1 error range", 1),
            resolution_budget: sample("resolve:candidates", "capped at 100", 1),
            over_limit: CoverageGapSample {
                total: 3,
                shown: vec![
                    CoverageGapRow {
                        path: "big.c".into(),
                        reason: DiscoverySkipReason::Oversized {
                            bytes: 2_000_000,
                            limit: 1_048_576,
                        }
                        .to_string(),
                    },
                    CoverageGapRow {
                        path: "weird.c".into(),
                        reason: "unparseable size reason".into(),
                    },
                ],
            },
            excluded_by_policy: sample("vendor/x.js", "excluded by policy", 1),
        };

        let summary = CoverageGapSummary::from_gaps(&gaps);
        let value = serde_json::to_value(&summary).expect("serialize");
        let obj = value.as_object().expect("json object");
        assert_eq!(obj.len(), 10, "expected all 10 categories: {obj:?}");

        for key in [
            "discovery_refused",
            "parse_failed",
            "pattern_recovered",
            "call_blind",
            "import_blind",
            "not_parsed",
            "partial_parse",
            "resolution_budget",
            "over_limit",
            "excluded_by_policy",
        ] {
            assert!(obj.contains_key(key), "missing key {key}");
        }

        assert_eq!(value["parse_failed"]["total"], 2);
        assert_eq!(value["parse_failed"]["shown"], 1);
        assert_eq!(value["parse_failed"]["truncated"], true);
        assert_eq!(value["parse_failed"]["paths"][0]["path"], "broken.rs");
        assert_eq!(value["parse_failed"]["paths"][0]["reason"], "syntax error");

        assert_eq!(value["over_limit"]["total"], 3);
        assert_eq!(value["over_limit"]["shown"], 2);
        assert_eq!(value["over_limit"]["truncated"], true);
        assert_eq!(value["over_limit"]["paths"][0]["bytes"], 2_000_000);
        assert_eq!(value["over_limit"]["paths"][0]["limit"], 1_048_576);
        assert!(value["over_limit"]["paths"][1]["bytes"].is_null());
        assert!(value["over_limit"]["paths"][1]["limit"].is_null());

        let roundtrip: CoverageGapSummary = serde_json::from_value(value).expect("deserialize");
        assert_eq!(roundtrip, summary);
    }
}
