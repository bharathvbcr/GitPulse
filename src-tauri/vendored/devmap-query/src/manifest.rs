use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::artifacts::{file_area, write_consumer_artifact};
use crate::model::*;
use devmap_analyze::model::*;
use devmap_analyze::{extraction_gaps, ExtractionGap};
use devmap_extract::languages::{AreaClass, PathPolicy};
use devmap_extract::model::*;
use devmap_resolve::model::ResolvedEdge;
use serde_json::{json, Value};

pub(crate) const CONSUMER_MAP_ENGINE: &str = "devmap-rust";
const DEAD_CANDIDATE_CAP: usize = 200;
/// Unwired candidates share the dead-symbol cap: both are debt lists read by an
/// agent for orientation, both are budget-bearing, and a second constant would
/// only let the two drift. The true total travels beside the list in
/// `liveness_meta.unwired`, so the cap costs no information.
pub(crate) const UNWIRED_CANDIDATE_CAP: usize = DEAD_CANDIDATE_CAP;
const DEPENDENTS_CAP: usize = 1_024;
/// Entry roots the lean manifest carries before the token budget bites.
const ENTRY_ROOT_CAP: usize = 20;
/// Subsystems the lean manifest carries.
const SUBSYSTEM_CAP: usize = 20;
/// Verified executable entry roots emitted per subsystem.
const SUBSYSTEM_ENTRY_POINT_CAP: usize = 6;
/// Cross-area boundary surfaces emitted per subsystem.
const SUBSYSTEM_BOUNDARY_SURFACE_CAP: usize = 6;
/// High-centrality critical files emitted per subsystem.
const SUBSYSTEM_CRITICAL_FILE_CAP: usize = 5;
/// Subsystems the consumer manifest (`repo_map.json`) carries after
/// production-file ranking and duplicate/root-area backfill.
pub const CONSUMER_SUBSYSTEM_CAP: usize = 64;
/// Auxiliary (non-production) areas the consumer manifest (`repo_map.json`)
/// carries in its separate `auxiliary_areas` section.
pub const CONSUMER_AUXILIARY_AREA_CAP: usize = 64;
/// Important files the lean manifest carries.
const IMPORTANT_FILE_CAP: usize = 15;

pub fn generate_manifest(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    freshness: FreshnessInfo,
) -> (Manifest, String) {
    let mut manifest = lean_manifest(extractions, analysis, freshness);
    let max_json_bytes = Budget::MANIFEST as usize * 4;
    let mut json_str = serde_json::to_string_pretty(&manifest).unwrap_or_default();
    while json_str.len() > max_json_bytes {
        if manifest.subsystems.pop().is_none()
            && manifest.entry_roots.pop().is_none()
            && manifest.important_files.pop().is_none()
        {
            break;
        }
        json_str = serde_json::to_string_pretty(&manifest).unwrap_or_default();
    }
    (manifest, json_str)
}

/// T1-bounded JSON used by token-budget tests. Identical to `generate_manifest`.
pub fn generate_lean_manifest_json(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    freshness: FreshnessInfo,
) -> String {
    generate_manifest(extractions, analysis, freshness).1
}

/// Consumer-schema map: the keys Python `repo_map.json` readers already look
/// up (`files`, `dependents`, `dead_symbol_candidates`, `liveness_meta`, …).
/// Not token-budgeted — agents need the file list, not a 2k-token sketch.
///
/// `repo_root` is the tree this generation indexed, and it is what makes
/// `package_managers` and `test_commands` answerable: both are questions about
/// files the extraction pass never sees (lock files are not indexable source)
/// or about manifest *contents* rather than manifest declarations. The same
/// parameter `build_code_graph_value` already takes, for the same reason.
///
/// `None` is a real state, not a default: the store can fail to record a repo
/// root, and a caller that cannot name the tree gets `*_computed: false` with
/// the reason attached rather than an empty list that looks derived.
pub fn generate_manifest_with_edges(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    freshness: FreshnessInfo,
    edges: &[ResolvedEdge],
    repo_root: Option<&Path>,
) -> (Manifest, String) {
    generate_manifest_with_edges_and_inventory_cap(
        extractions,
        analysis,
        freshness,
        edges,
        repo_root,
        None,
    )
}

/// Like [`generate_manifest_with_edges`], optionally stamping
/// `meta.devmap_rust.inventory_capped_from` when a capped inventory produced
/// the freshness digests so downstream validators never mistake a partial
/// snapshot for fresh.
pub fn generate_manifest_with_edges_and_inventory_cap(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    freshness: FreshnessInfo,
    edges: &[ResolvedEdge],
    repo_root: Option<&Path>,
    inventory_capped_from: Option<usize>,
) -> (Manifest, String) {
    generate_manifest_with_edges_and_packages(
        extractions,
        analysis,
        freshness,
        edges,
        repo_root,
        inventory_capped_from,
        None,
    )
}

/// Like [`generate_manifest_with_edges_and_inventory_cap`], using persisted
/// [`devmap_extract::PackageManifestSet`] boundaries to anchor subsystem areas,
/// file ownership, and inter-subsystem coupling while falling back cleanly to
/// directory-based grouping for unowned files.
pub fn generate_manifest_with_edges_and_packages(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    freshness: FreshnessInfo,
    edges: &[ResolvedEdge],
    repo_root: Option<&Path>,
    inventory_capped_from: Option<usize>,
    packages: Option<&devmap_extract::PackageManifestSet>,
) -> (Manifest, String) {
    let (lean, _) = generate_manifest(extractions, analysis, freshness.clone());
    let inventory = match repo_root {
        Some(root) => crate::inventory::scan(root),
        None => crate::inventory::RepoInventory::unavailable(
            "no repository root was recorded for this generation, so the \
             manifests and lock files that name a package manager or a test \
             command were never read",
        ),
    };
    let json = consumer_manifest_json(
        extractions,
        analysis,
        &freshness,
        &lean,
        edges,
        &inventory,
        inventory_capped_from,
        packages,
    );
    (lean, json)
}

/// Whether wiring evidence marks this file as an entry point.
///
/// One owner for the rule. `lean_manifest` truncates its answer to fit a token
/// budget and `code_graph.json` carries it uncapped, so having each derive
/// "what is an entry root" separately is how the two artifacts start
/// disagreeing about the same repository.
///
/// `ToolConfig` is here and `AmbientDeclaration` is not, though both are
/// file-level exemptions and both used to arrive as `TargetRoot`. An entry
/// root is where execution *starts* — `subsystem_map.is_entry_root` passes
/// this on to a reader as exactly that claim — and a `vite.config.ts` is such
/// a place while a `.d.ts` is a declaration the compiler consults and nothing
/// runs. The exemption each one earns is the same; the sentence they let a
/// consumer say is not.
pub(crate) fn is_entry_root(ext: &Extraction) -> bool {
    ext.wiring.iter().any(|w| {
        matches!(
            w.kind,
            WiringKind::ScriptEntry
                | WiringKind::FrameworkDecorator
                | WiringKind::TargetRoot
                | WiringKind::ToolConfig
        )
    })
}

/// Every entry-root file path, sorted and uncapped.
pub(crate) fn entry_root_paths(extractions: &[Extraction]) -> Vec<String> {
    let mut roots: Vec<String> = extractions
        .iter()
        .filter(|ext| is_entry_root(ext))
        .map(|ext| ext.file_path.clone())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

/// Where an important file sits in the ranking, or `None` if it is not one.
///
/// One owner for both halves of the rule, for the same reason `is_entry_root`
/// has one: the list is truncated and the truncation has to report a
/// *pre-truncation* total, so membership has to be applicable to the corpus a
/// second time. A copy of the `ends_with("PLAN.md")` chain beside the counter
/// is how the count and the list come to disagree about what they are counting,
/// and a separate predicate beside a separate ranking is how a file comes to be
/// in the list with no rank, or ranked and not in the list.
///
/// The list is cut at [`IMPORTANT_FILE_CAP`], so ordering it by path alone was
/// R7 inverted in the same shape `dead_symbol_candidates` was: fifteen
/// `docs/*_PLAN.md` files sort ahead of `package.json` and `pyproject.toml`
/// and take the whole cap, and the first thing an agent reads to orient itself
/// in a repository is fifteen plan documents and nothing that says what the
/// repository *is*. The four named manifests answer "what is this project and
/// how is it built"; the plan glob is unbounded and answers something narrower,
/// so the named ones rank first and the glob fills what is left.
fn important_file_rank(path: &str) -> Option<u8> {
    match path {
        "README.md" | "Cargo.toml" | "package.json" | "pyproject.toml" => Some(0),
        _ if path.ends_with("PLAN.md") => Some(1),
        _ => None,
    }
}

/// Every important file path, ranked and uncapped.
///
/// Ranked, then deduplicated by a total order — `(rank, path)` — so two builds
/// of one generation emit the same list in the same order (R4).
fn important_file_paths(extractions: &[Extraction]) -> Vec<String> {
    let mut files: Vec<(u8, String)> = extractions
        .iter()
        .filter_map(|ext| {
            important_file_rank(&ext.file_path).map(|rank| (rank, ext.file_path.clone()))
        })
        .collect();
    files.sort();
    files.dedup();
    files.into_iter().map(|(_, path)| path).collect()
}

fn path_in_area(path: &str, area: &str) -> bool {
    path.len() > area.len() && path.as_bytes()[area.len()] == b'/' && path.starts_with(area)
}

/// Deterministic dominant-directory projection of a Louvain community.
struct CommunitySelection<'a> {
    community: &'a CommunityReport,
    area: String,
    area_class: AreaClass,
    representative_path: String,
    #[allow(dead_code)]
    entry_points: Vec<String>,
    prod_member_count: usize,
    total_member_count: usize,
    coupling_count: usize,
    public_symbol_count: usize,
}

/// Communities partitioned into production subsystems and auxiliary areas.
struct PartitionedCommunities<'a> {
    production: Vec<CommunitySelection<'a>>,
    auxiliary: Vec<CommunitySelection<'a>>,
}

/// Select a community's dominant directory, architectural class, and
/// representative files.
///
/// Classifies members via `PathPolicy::classify_area_path`, preferring
/// production members whenever any exist (else non-test auxiliary members,
/// else all members). Prefers non-root directories whenever any non-root
/// candidate exists, choosing the directory with the highest member count and
/// breaking ties deterministically by shorter path length and then
/// lexicographical order.
fn select_community_representative(comm: &CommunityReport) -> Option<CommunitySelection<'_>> {
    if comm.members.is_empty() {
        return None;
    }
    let mut prod_members: Vec<&str> = Vec::new();
    let mut non_test_aux_members: Vec<&str> = Vec::new();
    for path in comm.members.iter().map(String::as_str) {
        let class = PathPolicy::classify_area_path(path);
        if class.is_production() {
            prod_members.push(path);
        } else if class != AreaClass::Test {
            non_test_aux_members.push(path);
        }
    }
    let prod_member_count = prod_members.len();
    let total_member_count = comm.members.len();

    let candidates: Vec<&str> = if prod_member_count > 0 {
        prod_members
    } else if !non_test_aux_members.is_empty() {
        non_test_aux_members
    } else {
        comm.members.iter().map(String::as_str).collect()
    };

    let mut by_area: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for path in candidates {
        by_area.entry(file_area(path)).or_default().insert(path);
    }

    let has_non_root = by_area.keys().any(|area| area != ".");
    let (area, dominant_members) = if let Some(explicit) = comm
        .dominant_area
        .as_deref()
        .filter(|a| !a.is_empty() && *a != ".")
    {
        let members = by_area.remove(explicit).unwrap_or_default();
        (explicit.to_string(), members)
    } else {
        by_area
            .into_iter()
            .filter(|(area, _)| !has_non_root || area != ".")
            .min_by(|(left_area, left_members), (right_area, right_members)| {
                right_members
                    .len()
                    .cmp(&left_members.len())
                    .then_with(|| left_area.len().cmp(&right_area.len()))
                    .then_with(|| left_area.cmp(right_area))
            })?
    };

    let representative_path = comm
        .member_centrality
        .iter()
        .map(|item| item.path.as_str())
        .find(|path| {
            path_in_area(path, &area)
                && if prod_member_count > 0 {
                    PathPolicy::classify_area_path(path).is_production()
                } else {
                    !devmap_extract::languages::is_test_path(path)
                }
        })
        .or_else(|| dominant_members.iter().next().copied())
        .or_else(|| {
            comm.members
                .iter()
                .map(String::as_str)
                .find(|path| path_in_area(path, &area))
        })
        .or_else(|| comm.members.first().map(String::as_str))?
        .to_string();
    let entry_points = dominant_members
        .into_iter()
        .take(2)
        .map(str::to_string)
        .collect();
    let area_class = match PathPolicy::classify_area_path(&area) {
        AreaClass::Production if prod_member_count == 0 => {
            PathPolicy::classify_area_path(&representative_path)
        }
        other => other,
    };

    Some(CommunitySelection {
        community: comm,
        area,
        area_class,
        representative_path,
        entry_points,
        prod_member_count,
        total_member_count,
        coupling_count: 0,
        public_symbol_count: 0,
    })
}

fn effective_community_area(
    selection: &CommunitySelection<'_>,
    packages: Option<&devmap_extract::PackageManifestSet>,
) -> String {
    selection
        .community
        .package_root
        .as_deref()
        .filter(|root| !root.is_empty())
        .map(str::to_string)
        .or_else(|| {
            packages
                .and_then(|pkgs| pkgs.owner_of(&selection.representative_path))
                .filter(|pkg| !pkg.root_dir.is_empty())
                .map(|pkg| pkg.root_dir.clone())
        })
        .unwrap_or_else(|| selection.area.clone())
}

fn effective_area_class(area: &str, selection: &CommunitySelection<'_>) -> AreaClass {
    match PathPolicy::classify_area_path(area) {
        AreaClass::Production if selection.prod_member_count == 0 => selection.area_class,
        other => other,
    }
}

/// Partition communities by `AreaClass` (production vs auxiliary) and rank
/// each tier by member count descending, then cross-area coupling count
/// descending, then public symbol count descending, before lexicographical
/// area path and deterministic identity tie-breakers.
fn ranked_communities<'a>(
    communities: &'a [CommunityReport],
    coupling_by_area: &BTreeMap<String, usize>,
    public_symbols_by_path: &BTreeMap<&str, usize>,
    packages: Option<&devmap_extract::PackageManifestSet>,
) -> PartitionedCommunities<'a> {
    let mut production: Vec<CommunitySelection<'a>> = Vec::new();
    let mut auxiliary: Vec<CommunitySelection<'a>> = Vec::new();

    for mut selection in communities
        .iter()
        .filter_map(select_community_representative)
    {
        let effective_area = effective_community_area(&selection, packages);
        selection.area_class = effective_area_class(&effective_area, &selection);
        selection.coupling_count = coupling_by_area
            .get(&effective_area)
            .or_else(|| coupling_by_area.get(&selection.area))
            .copied()
            .unwrap_or(0);
        selection.public_symbol_count = selection
            .community
            .members
            .iter()
            .filter(|path| {
                selection.prod_member_count == 0 || !devmap_extract::languages::is_test_path(path)
            })
            .map(|path| {
                public_symbols_by_path
                    .get(path.as_str())
                    .copied()
                    .unwrap_or(0)
            })
            .sum();
        if selection.area_class.is_production() {
            production.push(selection);
        } else {
            auxiliary.push(selection);
        }
    }

    production.sort_by(|a, b| {
        b.prod_member_count
            .cmp(&a.prod_member_count)
            .then_with(|| b.total_member_count.cmp(&a.total_member_count))
            .then_with(|| b.coupling_count.cmp(&a.coupling_count))
            .then_with(|| b.public_symbol_count.cmp(&a.public_symbol_count))
            .then_with(|| a.area.cmp(&b.area))
            .then_with(|| a.representative_path.cmp(&b.representative_path))
            .then_with(|| a.community.members.cmp(&b.community.members))
            .then_with(|| a.community.name.cmp(&b.community.name))
            .then_with(|| a.community.community_id.cmp(&b.community.community_id))
    });
    auxiliary.sort_by(|a, b| {
        b.total_member_count
            .cmp(&a.total_member_count)
            .then_with(|| b.coupling_count.cmp(&a.coupling_count))
            .then_with(|| b.public_symbol_count.cmp(&a.public_symbol_count))
            .then_with(|| a.area_class.cmp(&b.area_class))
            .then_with(|| a.area.cmp(&b.area))
            .then_with(|| a.representative_path.cmp(&b.representative_path))
            .then_with(|| a.community.members.cmp(&b.community.members))
            .then_with(|| a.community.name.cmp(&b.community.name))
            .then_with(|| a.community.community_id.cmp(&b.community.community_id))
    });

    PartitionedCommunities {
        production,
        auxiliary,
    }
}

fn pre_ranking_area_coupling(
    file_paths: &BTreeSet<&str>,
    edges: &[ResolvedEdge],
    packages: Option<&devmap_extract::PackageManifestSet>,
    community_roots: &[String],
) -> BTreeMap<String, usize> {
    let mut member_file: BTreeMap<&str, &str> = BTreeMap::new();
    for edge in edges {
        if edge.edge_kind == EdgeKind::MemberOf
            && !file_paths.contains(edge.target_file.as_str())
            && file_paths.contains(edge.source_file.as_str())
        {
            member_file
                .entry(edge.target_file.as_str())
                .and_modify(|existing| {
                    if devmap_extract::languages::is_test_path(existing)
                        && !devmap_extract::languages::is_test_path(edge.source_file.as_str())
                    {
                        *existing = edge.source_file.as_str();
                    }
                })
                .or_insert(edge.source_file.as_str());
        }
    }
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for edge in edges {
        if !is_area_coupling_edge(edge)
            || crate::code_graph::confidence_label(edge.confidence.0) != "extracted"
            || edge.source_file == edge.target_file
            || is_contract_node(&edge.source_file)
            || is_contract_node(&edge.target_file)
        {
            continue;
        }
        let Some(src) = endpoint_file(&edge.source_file, file_paths, &member_file) else {
            continue;
        };
        let Some(dst) = endpoint_file(&edge.target_file, file_paths, &member_file) else {
            continue;
        };
        if devmap_extract::languages::is_test_path(src)
            || devmap_extract::languages::is_test_path(dst)
        {
            continue;
        }
        let from = file_owner_area(src, packages, community_roots);
        let to = file_owner_area(dst, packages, community_roots);
        if from != to {
            *counts.entry(from).or_default() += 1;
            *counts.entry(to).or_default() += 1;
        }
    }
    counts
}

fn lean_manifest(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    freshness: FreshnessInfo,
) -> Manifest {
    let mut subsystems = Vec::new();
    let mut entry_roots = Vec::new();
    let mut important_files = Vec::new();

    let all_entry_roots = entry_root_paths(extractions);
    let entry_root_set: BTreeSet<&str> = all_entry_roots.iter().map(String::as_str).collect();
    entry_roots.extend(all_entry_roots.clone());
    important_files.extend(important_file_paths(extractions));

    entry_roots.truncate(ENTRY_ROOT_CAP);
    important_files.truncate(IMPORTANT_FILE_CAP);

    let public_symbol_counts: BTreeMap<&str, usize> = extractions
        .iter()
        .map(|ext| {
            let count = ext
                .symbols
                .iter()
                .filter(|sym| {
                    sym.kind != SymbolKind::File && crate::snapshots::is_public_symbol(sym, ext)
                })
                .count();
            (ext.file_path.as_str(), count)
        })
        .collect();
    let empty_coupling = BTreeMap::new();
    let partitioned = ranked_communities(
        &analysis.communities,
        &empty_coupling,
        &public_symbol_counts,
        None,
    );
    let lean_candidates = if partitioned.production.is_empty() {
        partitioned.auxiliary
    } else {
        partitioned.production
    };
    for selection in lean_candidates.into_iter().take(SUBSYSTEM_CAP) {
        let comm = selection.community;
        let area =
            (!selection.area.is_empty() && selection.area != ".").then_some(selection.area.clone());
        let centrality_rank: BTreeMap<&str, usize> = comm
            .member_centrality
            .iter()
            .enumerate()
            .map(|(rank, item)| (item.path.as_str(), rank))
            .collect();
        let mut verified_entries: Vec<String> = match area.as_deref() {
            Some(dir) => extractions
                .iter()
                .map(|ext| ext.file_path.as_str())
                .filter(|path| {
                    path_in_area(path, dir)
                        && !devmap_extract::languages::is_test_path(path)
                        && entry_root_set.contains(path)
                })
                .map(str::to_string)
                .collect(),
            None => Vec::new(),
        };
        verified_entries.sort_by(|a, b| {
            let rank_a = centrality_rank
                .get(a.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            let rank_b = centrality_rank
                .get(b.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            rank_a.cmp(&rank_b).then_with(|| a.cmp(b))
        });
        verified_entries.dedup();
        verified_entries.truncate(SUBSYSTEM_ENTRY_POINT_CAP);

        subsystems.push(SubsystemEntry {
            name: comm.name.clone(),
            path: selection.representative_path,
            area,
            entry_points: verified_entries,
        });
    }

    Manifest {
        subsystems,
        entry_roots,
        important_files,
        freshness,
    }
}

/// Findings per Python `Confidence` tier.
///
/// Keyed through `code_graph.rs::confidence_label`, the one owner of the
/// numeric-to-tier mapping, so `repo_map.json` and `code_graph.json` can never
/// disagree about which tier a finding is in. Every tier is emitted, zero
/// included: an absent key would read as "not counted", and "no confident
/// findings" is a result worth stating.
fn confidence_histogram<'a>(
    reports: impl Iterator<Item = &'a DeadSymbolReport>,
) -> BTreeMap<&'static str, usize> {
    let mut counts: BTreeMap<&'static str, usize> =
        [("extracted", 0), ("inferred", 0), ("ambiguous", 0)]
            .into_iter()
            .collect();
    for report in reports {
        *counts
            .entry(crate::code_graph::confidence_label(report.confidence))
            .or_insert(0) += 1;
    }
    counts
}

#[allow(clippy::too_many_arguments)]
fn consumer_manifest_json(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    freshness: &FreshnessInfo,
    lean: &Manifest,
    edges: &[ResolvedEdge],
    inventory: &crate::inventory::RepoInventory,
    inventory_capped_from: Option<usize>,
    packages: Option<&devmap_extract::PackageManifestSet>,
) -> String {
    let mut languages: BTreeSet<String> = BTreeSet::new();
    // Frameworks, from the routes that prove them.
    //
    // This was the literal `[]` while `wiki.py:285` rendered a "## Frameworks"
    // section from it and `mcp/handlers/map.py:327` put it in the map envelope,
    // so both were permanently blank with nothing saying why.
    //
    // The evidence is the route extractor's own `framework` field: a framework
    // is named here because `frameworks.rs` matched its route syntax in this
    // repository's source, not because a filename or a dependency list looked
    // like it. That is a narrower claim than the Python writer's — it can only
    // see frameworks that declare routes — and it is a claim this producer can
    // actually support. A `BTreeSet` because the order has to be the same on
    // two renderings of one generation (R4).
    let mut frameworks: BTreeSet<String> = BTreeSet::new();
    let mut files = Vec::new();
    let community_roots: Vec<String> = {
        let mut roots: BTreeSet<String> = BTreeSet::new();
        for comm in &analysis.communities {
            if let Some(root) = comm.package_root.as_deref().filter(|r| !r.is_empty()) {
                roots.insert(root.to_string());
            }
        }
        let mut list: Vec<String> = roots.into_iter().collect();
        list.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        list
    };
    for ext in extractions {
        let lang = if ext.language == "c" {
            devmap_extract::model::code_language_of(&ext.language, &ext.engine)
        } else {
            ext.language.as_str()
        };
        if !lang.is_empty() && lang != "unknown" {
            languages.insert(lang.to_string());
        }
        for route in &ext.routes {
            if !route.framework.is_empty() {
                frameworks.insert(route.framework.clone());
            }
        }
        let area = file_owner_area(&ext.file_path, packages, &community_roots);
        // No `summary` key. It was emitted as a constant `""` on every one of
        // these entries — 1,306 of them on this repository — and nothing reads
        // it: not the Python consumers, not the agent guides, not the visualizer
        // (which reads `summary` off *subsystems*, a different structure that
        // keeps its own). A field that always holds the same empty value is
        // bytes in a file agents are told to open, and nothing else.
        files.push(json!({
            "path": ext.file_path,
            "area": area,
            "kind": file_kind(&ext.file_path, lang),
            "language": lang,
        }));
    }
    files.sort_by(|left, right| {
        left["path"]
            .as_str()
            .unwrap_or("")
            .cmp(right["path"].as_str().unwrap_or(""))
    });

    let (dependents, dependents_total) = build_dependents(edges);
    // R7: rank, then truncate. This took the first `DEAD_CANDIDATE_CAP` in
    // `analyze()`'s extraction order, which is file order — so 250 findings at
    // 0.4 declared before 5 at 0.9 filled the list and every confident one fell
    // off the end. The counts were honest (`{shown: 200, total: 255,
    // truncated: true}`); the cut was not, and a consumer told to prefer the
    // `extracted` tier saw none of it.
    //
    // Sorted by confidence descending, then by the identity itself so two
    // builds of one generation are byte-identical. `latest_dead_symbols` in the
    // store already sorts `is_exempt, confidence DESC, …`; this is that rule
    // applied to the path that reads the analysis blob instead.
    let mut ranked: Vec<&_> = analysis
        .dead_symbols
        .iter()
        .filter(|report| !report.is_exempt)
        .collect();
    ranked.sort_by(|left, right| {
        confidence_millis(right.confidence)
            .cmp(&confidence_millis(left.confidence))
            .then_with(|| left.file_path.cmp(&right.file_path))
            .then_with(|| left.symbol_name.cmp(&right.symbol_name))
    });
    let dead_symbol_total = ranked.len();
    let dead_by_confidence_total = confidence_histogram(ranked.iter().copied());
    let dead_symbol_candidates: Vec<String> = ranked
        .iter()
        .take(DEAD_CANDIDATE_CAP)
        .map(|report| format!("{}::{}", report.file_path, report.symbol_name))
        .collect();
    let dead_by_confidence_shown =
        confidence_histogram(ranked.iter().copied().take(DEAD_CANDIDATE_CAP));

    // A subsystem `area` must be a real directory prefix, not a cluster label.
    //
    // `files[].area` is the file's parent directory (`file_area`) while this
    // used `entry.name`, which clustering generates as `community-1`. The two
    // never joined: `subsystem_map.area_for_path` matches an area against a
    // path, so every lookup silently found nothing, and the artifact contract
    // ("some file lives under this area") was violated for every entry.
    //
    // Derived from the subsystem's own representative file so both fields come
    // from one rule. An area with no file under it is dropped rather than
    // emitted empty — a subsystem nothing belongs to is not a subsystem, and
    // emitting it would keep the join broken while looking populated.
    let file_paths: BTreeSet<&str> = extractions
        .iter()
        .map(|ext| ext.file_path.as_str())
        .collect();
    let entry_root_set: BTreeSet<&str> = extractions
        .iter()
        .filter(|ext| is_entry_root(ext))
        .map(|ext| ext.file_path.as_str())
        .collect();
    let public_symbol_counts: BTreeMap<&str, usize> = extractions
        .iter()
        .map(|ext| {
            let count = ext
                .symbols
                .iter()
                .filter(|sym| {
                    sym.kind != SymbolKind::File && crate::snapshots::is_public_symbol(sym, ext)
                })
                .count();
            (ext.file_path.as_str(), count)
        })
        .collect();
    let coupling_by_area =
        pre_ranking_area_coupling(&file_paths, edges, packages, &community_roots);
    let partitioned = ranked_communities(
        &analysis.communities,
        &coupling_by_area,
        &public_symbol_counts,
        packages,
    );
    let subsystems_total = partitioned.production.len();
    let auxiliary_areas_total = partitioned.auxiliary.len();
    let mut auxiliary_by_category_total: BTreeMap<&'static str, usize> = BTreeMap::new();
    for selection in &partitioned.auxiliary {
        *auxiliary_by_category_total
            .entry(selection.area_class.as_str())
            .or_default() += 1;
    }

    fn collect_tier<'a>(
        selections: Vec<CommunitySelection<'a>>,
        cap: usize,
        seen_areas: &mut BTreeSet<String>,
        file_paths: &BTreeSet<&str>,
        packages: Option<&devmap_extract::PackageManifestSet>,
    ) -> (Vec<(CommunitySelection<'a>, String)>, usize) {
        let mut kept_tier = Vec::new();
        let mut dropped_no_area = 0usize;
        for selection in selections {
            if kept_tier.len() >= cap {
                break;
            }
            let area = effective_community_area(&selection, packages);
            if area == "." {
                dropped_no_area += 1;
                continue;
            }
            let prefix = format!("{area}/");
            let has_indexed_files = file_paths
                .range(prefix.as_str()..)
                .next()
                .is_some_and(|path| path.starts_with(&prefix))
                || packages
                    .and_then(|pkgs| pkgs.package_by_root(&area))
                    .is_some_and(|_| {
                        file_paths.iter().any(|path| {
                            packages
                                .and_then(|pkgs| pkgs.owner_of(path))
                                .is_some_and(|pkg| pkg.root_dir == area)
                        })
                    });
            if !has_indexed_files {
                dropped_no_area += 1;
                continue;
            }
            if !seen_areas.insert(area.clone()) {
                continue;
            }
            kept_tier.push((selection, area));
        }
        (kept_tier, dropped_no_area)
    }

    let mut seen_areas: BTreeSet<String> = BTreeSet::new();
    let (kept_prod, subsystems_dropped_no_area) = collect_tier(
        partitioned.production,
        CONSUMER_SUBSYSTEM_CAP,
        &mut seen_areas,
        &file_paths,
        packages,
    );
    let (kept_aux, auxiliary_areas_dropped_no_area) = collect_tier(
        partitioned.auxiliary,
        CONSUMER_AUXILIARY_AREA_CAP,
        &mut seen_areas,
        &file_paths,
        packages,
    );
    let mut auxiliary_by_category_shown: BTreeMap<&'static str, usize> = BTreeMap::new();
    for (selection, _) in &kept_aux {
        *auxiliary_by_category_shown
            .entry(selection.area_class.as_str())
            .or_default() += 1;
    }

    // The areas a consumer can resolve a path to across BOTH tiers, longest
    // first — the order `subsystem_map.area_for_path` matches in, so adjacency
    // and handoffs are computed in the combined vocabulary of `subsystems` and
    // `auxiliary_areas`.
    let mut area_classes: BTreeMap<String, AreaClass> = BTreeMap::new();
    for (selection, area) in kept_prod.iter().chain(kept_aux.iter()) {
        area_classes.insert(area.clone(), selection.area_class);
    }
    let mut lookup_areas: Vec<String> = kept_prod
        .iter()
        .chain(kept_aux.iter())
        .map(|(_, area)| area.clone())
        .collect();
    lookup_areas.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    let AreaCoupling {
        adjacency,
        depends_on,
        depended_by,
        handoffs,
        handoff_targets,
        external_call_areas,
        contract_handoffs,
        cross_area_inbound,
        inbound_callers,
        unresolved_endpoints,
    } = area_adjacency(&lookup_areas, &file_paths, edges, packages);
    let extractions_by_path: BTreeMap<&str, &Extraction> = extractions
        .iter()
        .map(|ext| (ext.file_path.as_str(), ext))
        .collect();
    let dependents_count_of = |path: &str| -> usize {
        dependents_total
            .get(path)
            .copied()
            .unwrap_or_else(|| dependents.get(path).map_or(0, Vec::len))
    };
    let inbound_caller_count_of =
        |path: &str| -> usize { inbound_callers.get(path).map_or(0, BTreeSet::len) };
    // `/`-prefixed and lowercased once per file, for the role rules below. The
    // leading slash is what lets a token like `/tests/` anchor on a segment
    // boundary rather than matching `mytests/`.
    let lowered_paths: BTreeMap<&str, String> = file_paths
        .iter()
        .map(|path| {
            (
                *path,
                format!("/{}", path.replace('\\', "/").trim_start_matches('/'))
                    .to_ascii_lowercase(),
            )
        })
        .collect();

    #[derive(Default)]
    struct TierCounters {
        neighbors_shown: usize,
        neighbors_total: usize,
        handoff_paths_shown: usize,
        handoff_paths_total: usize,
        boundary_surfaces_shown: usize,
        boundary_surfaces_total: usize,
        role_files_shown: usize,
        role_files_total: usize,
    }

    let build_tier_entries = |tier: &[(CommunitySelection<'_>, String)],
                              include_category: bool|
     -> (Vec<Value>, TierCounters) {
        let mut counters = TierCounters::default();
        let entries = tier
            .iter()
            .map(|(selection, area)| {
                let comm = Some(selection.community);
                let coupled = adjacency.get(area);
                let total = coupled.map_or(0, BTreeMap::len);
                // Ranked by how many coupling edges run between the two areas, then
                // by name so a tie is not decided by hash order (R4). Emitted in
                // rank order rather than alphabetically: membership is what the
                // policy gate asks, but a reader deciding which coupling matters
                // needs the strongest first, and the cap has to cut the weakest.
                let names = ranked_area_names(coupled, SUBSYSTEM_NEIGHBOR_CAP);
                counters.neighbors_shown += names.len();
                counters.neighbors_total += total;
                let outgoing = depends_on.get(area);
                let incoming = depended_by.get(area);
                let fan_out = outgoing.map_or(0, BTreeMap::len);
                let fan_in = incoming.map_or(0, BTreeMap::len);
                let depends_on_names = ranked_area_names(outgoing, SUBSYSTEM_NEIGHBOR_CAP);
                let depended_by_names = ranked_area_names(incoming, SUBSYSTEM_NEIGHBOR_CAP);
                // The same coupling at file granularity and with its direction
                // kept. `neighbors` answers "which areas is this one bound to";
                // `handoff_paths` answers "through which files does this one reach
                // them", which is what the generated agent guide's step 6 tells an
                // agent to follow. Ranked and tie-broken by the same rule, so the
                // strongest flow survives the cap and the order is not hash order.
                let crossings = handoffs.get(area);
                let target_map = handoff_targets.get(area);
                let contract_crossings = contract_handoffs.get(area);
                let handoff_total = crossings.map_or(0, BTreeMap::len);
                let mut ranked_handoffs: Vec<(&(&str, &str), &usize)> = crossings
                    .map(|map| map.iter().collect())
                    .unwrap_or_default();
                // Contract-mediated handoffs represent explicit cross-boundary
                // protocol/schema couplings (often across languages) whose edge
                // count is small (1 per shared contract) compared to intra-language
                // call volume. Prioritize them ahead of lower-level call pairs so
                // they survive `SUBSYSTEM_HANDOFF_CAP` while keeping deterministic
                // count + lexical tie-breaking.
                ranked_handoffs.sort_by(|left, right| {
                    let left_contract =
                        contract_crossings.is_some_and(|set| set.contains(left.0));
                    let right_contract =
                        contract_crossings.is_some_and(|set| set.contains(right.0));
                    right_contract
                        .cmp(&left_contract)
                        .then_with(|| right.1.cmp(left.1))
                        .then_with(|| left.0.cmp(right.0))
                });
                let mut handoff_paths: Vec<String> = Vec::new();
                let mut cross_tier_handoffs: Vec<Value> = Vec::new();
                for ((source, target), _) in ranked_handoffs.iter().take(SUBSYSTEM_HANDOFF_CAP) {
                    let display = format!("{source} -> {target}");
                    if let Some(target_area) = target_map.and_then(|map| map.get(&(*source, *target)))
                    {
                        let target_class = area_classes
                            .get(target_area)
                            .copied()
                            .unwrap_or_else(|| PathPolicy::classify_area_path(target_area));
                        if selection.area_class.is_production() != target_class.is_production() {
                            cross_tier_handoffs.push(json!({
                                "path": display,
                                "target_area": target_area,
                                "target_tier": if target_class.is_production() {
                                    "production"
                                } else {
                                    "auxiliary"
                                },
                                "target_category": target_class.as_str(),
                            }));
                        }
                    }
                    handoff_paths.push(display);
                }
                counters.handoff_paths_shown += handoff_paths.len();
                counters.handoff_paths_total += handoff_total;
                // The area's own files, in the map's sorted order so the
                // buckets are deterministic (R4). `kept` guarantees at least one,
                // so every area gets a non-empty answer.
                let area_files: Vec<&str> = file_paths
                    .iter()
                    .copied()
                    .filter(|path| {
                        resolved_area_with_packages(path, &lookup_areas, packages) == *area
                    })
                    .collect();
                let prod_files: Vec<&str> = area_files
                    .iter()
                    .copied()
                    .filter(|path| !devmap_extract::languages::is_test_path(path))
                    .collect();
                let candidate_files: &[&str] = if prod_files.is_empty() {
                    &area_files
                } else {
                    &prod_files
                };

                // Verified executable entry roots: strictly in-area non-test files
                // matching `is_entry_root`, ranked by inbound callers then path.
                let mut verified_entry_points: Vec<(&str, usize)> = prod_files
                    .iter()
                    .copied()
                    .filter(|path| entry_root_set.contains(path))
                    .map(|path| {
                        let inbound = dependents_count_of(path).max(inbound_caller_count_of(path));
                        (path, inbound)
                    })
                    .collect();
                verified_entry_points.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                let entry_points: Vec<&str> = verified_entry_points
                    .into_iter()
                    .take(SUBSYSTEM_ENTRY_POINT_CAP)
                    .map(|(path, _)| path)
                    .collect();

                // Cross-area boundary surfaces: in-area non-test files with at
                // least one cross-area inbound caller, ranked by cross-area caller
                // count, public symbol count, and path.
                let area_cross_inbound = cross_area_inbound.get(area);
                let mut ranked_boundaries: Vec<(&str, usize, usize)> = prod_files
                    .iter()
                    .copied()
                    .filter_map(|path| {
                        let callers = area_cross_inbound
                            .and_then(|map| map.get(path))
                            .map_or(0, BTreeSet::len);
                        if callers == 0 {
                            return None;
                        }
                        let pub_syms = public_symbol_counts.get(path).copied().unwrap_or(0);
                        Some((path, callers, pub_syms))
                    })
                    .collect();
                ranked_boundaries.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| b.2.cmp(&a.2))
                        .then_with(|| a.0.cmp(b.0))
                });
                counters.boundary_surfaces_total += ranked_boundaries.len();
                let boundary_surfaces: Vec<Value> = ranked_boundaries
                    .into_iter()
                    .take(SUBSYSTEM_BOUNDARY_SURFACE_CAP)
                    .map(|(path, cross_area_callers, public_symbols)| {
                        json!({
                            "path": path,
                            "cross_area_callers": cross_area_callers,
                            "public_symbols": public_symbols,
                        })
                    })
                    .collect();
                counters.boundary_surfaces_shown += boundary_surfaces.len();

                // Critical files: in-area non-test files (or all area files when
                // no non-test files exist) ranked by `build_dependents` inbound
                // centrality, then total coupling callers, public symbols, and path.
                let mut ranked_critical: Vec<(&str, usize, usize, usize)> = candidate_files
                    .iter()
                    .copied()
                    .map(|path| {
                        (
                            path,
                            dependents_count_of(path),
                            inbound_caller_count_of(path),
                            public_symbol_counts.get(path).copied().unwrap_or(0),
                        )
                    })
                    .collect();
                ranked_critical.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| b.2.cmp(&a.2))
                        .then_with(|| b.3.cmp(&a.3))
                        .then_with(|| a.0.cmp(b.0))
                });
                let critical_files: Vec<&str> = ranked_critical
                    .into_iter()
                    .take(SUBSYSTEM_CRITICAL_FILE_CAP)
                    .map(|(path, _, _, _)| path)
                    .collect();

                let (buckets, bucket_counts) = role_buckets(
                    &area_files,
                    &lowered_paths,
                    &extractions_by_path,
                    &external_call_areas,
                );
                counters.role_files_shown += buckets.values().map(Vec::len).sum::<usize>();
                counters.role_files_total += bucket_counts.values().sum::<usize>();
                let has_entry_root = bucket_counts.contains_key("entry")
                    || area_files.iter().any(|path| {
                        !devmap_extract::languages::is_test_path(path)
                            && extractions_by_path.get(*path).is_some_and(|ext| {
                                !ext.wiring.iter().any(|w| {
                                    matches!(w.kind, WiringKind::TestFile | WiringKind::Fixture)
                                }) && is_entry_root(ext)
                            })
                    });
                let layer = subsystem_layer(has_entry_root, fan_in, fan_out);
                let key_exports = subsystem_key_exports(&area_files, &extractions_by_path);
                let mut obj = json!({
                    "area": area,
                    "layer": layer,
                    "summary": subsystem_summary(
                        area,
                        layer,
                        &area_files,
                        &bucket_counts,
                        &key_exports,
                        fan_out,
                        fan_in,
                        &extractions_by_path,
                    ),
                    "entry_points": entry_points,
                    "boundary_surfaces": boundary_surfaces,
                    "critical_files": critical_files,
                    "neighbors": names,
                    "depends_on": depends_on_names,
                    "depended_by": depended_by_names,
                    "key_exports": key_exports,
                    "handoff_paths": handoff_paths,
                    "role_files": buckets,
                    // The real per-role totals. Without these the capped sample
                    // reads as an inventory: four names in `tests` says "this
                    // subsystem has four tests" to every consumer that does not
                    // know about the cap.
                    "role_file_counts": bucket_counts,
                });
                if let Some(map) = obj.as_object_mut() {
                    if include_category {
                        map.insert(
                            "category".to_string(),
                            json!(selection.area_class.as_str()),
                        );
                    }
                    if !cross_tier_handoffs.is_empty() {
                        map.insert(
                            "cross_tier_handoffs".to_string(),
                            Value::Array(cross_tier_handoffs),
                        );
                    }
                    if let Some(pkg) = packages.and_then(|pkgs| pkgs.package_by_root(area)) {
                        let internal_deps: Vec<&str> = pkg
                            .dependencies
                            .iter()
                            .filter_map(|dep| {
                                dep.target_package_id
                                    .as_deref()
                                    .and_then(|id| packages.and_then(|p| p.package_by_id(id)))
                                    .filter(|target| !target.root_dir.is_empty())
                                    .map(|target| target.root_dir.as_str())
                            })
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect();
                        map.insert(
                            "package".to_string(),
                            json!({
                                "package_id": pkg.package_id,
                                "name": pkg.name,
                                "ecosystem": pkg.ecosystem,
                                "manifest_path": pkg.manifest_path,
                                "internal_dependencies": internal_deps,
                            }),
                        );
                    }
                    if let Some(c) = comm {
                        if !c.sub_clusters.is_empty() {
                            let nested: Vec<Value> = c
                                .sub_clusters
                                .iter()
                                .map(|sub| {
                                    json!({
                                        "name": sub.name,
                                        "area": sub.area,
                                        "file_count": sub.members.len(),
                                        "cohesion_score": sub.cohesion_score,
                                        "sample_files": sub.members.iter().take(4).collect::<Vec<_>>(),
                                    })
                                })
                                .collect();
                            map.insert("sub_clusters".to_string(), Value::Array(nested));
                        }
                    }
                }
                obj
            })
            .collect();
        (entries, counters)
    };

    let (subsystems, sub_counters) = build_tier_entries(&kept_prod, false);
    let (auxiliary_areas, aux_counters) = build_tier_entries(&kept_aux, true);
    let important_files_total = important_file_paths(extractions).len();

    let (graph_degraded, graph_degraded_reason) = match &analysis.status {
        AnalysisStatus::Ok => (false, String::new()),
        AnalysisStatus::Partial { reason } => (true, format!("partial: {reason}")),
        AnalysisStatus::Timeout { reason } => (true, format!("timeout: {reason}")),
    };
    let entry_root_total = entry_root_paths(extractions).len();
    // Mirrors `code_graph.json`: the marker is written only when the component
    // pass could not answer, so a populated list and a "never computed" note
    // are never both published.
    let unreachable_unreliable = analysis.dead_clusters.refused_oversized_graph
        || !matches!(analysis.status, AnalysisStatus::Ok);
    let unreachable_unavailable = if unreachable_unreliable {
        serde_json::json!({
            "unreachable_files": "the component pass could not answer \
                 reachability for this generation: it refused an oversized \
                 graph, or call coverage had a hole and one missing edge into \
                 a component invalidates the whole finding",
        })
    } else {
        serde_json::json!({})
    };

    let all_unwired = devmap_analyze::unwired_candidates(extractions, edges);
    let unwired_excluded = all_unwired.excluded_coverage_loss;
    let unwired_excluded_import_blind = all_unwired.excluded_import_blind;
    let unwired_excluded_not_code = all_unwired.excluded_not_code;
    let unwired_excluded_not_code_reasons: serde_json::Map<String, Value> = all_unwired
        .excluded_not_code_reasons
        .iter()
        .map(|(reason, count)| (reason.to_string(), json!(count)))
        .collect();
    let unwired_excluded_exempt = all_unwired.excluded_exempt;
    let unwired_excluded_directory_unit = all_unwired.excluded_directory_unit;
    let unwired_excluded_import_blind_files: Vec<String> = all_unwired
        .excluded_import_blind_paths
        .iter()
        .take(UNWIRED_CANDIDATE_CAP)
        .cloned()
        .collect();
    let all_unwired_detailed = all_unwired.resolved_candidates();
    let unwired_total = all_unwired_detailed.len();
    let unwired_detailed_shown: Vec<devmap_analyze::UnwiredCandidate> = all_unwired_detailed
        .into_iter()
        .take(UNWIRED_CANDIDATE_CAP)
        .collect();
    let unwired_shown: Vec<String> = unwired_detailed_shown
        .iter()
        .map(|candidate| candidate.path.clone())
        .collect();
    let mut import_blind_files: Vec<String> = extraction_gaps(extractions)
        .into_iter()
        .filter(|entry| entry.gap == ExtractionGap::ImportBlind)
        .map(|entry| entry.path)
        .collect();
    import_blind_files.sort();
    import_blind_files.dedup();
    let import_blind_total = import_blind_files.len();
    import_blind_files.truncate(UNWIRED_CANDIDATE_CAP);
    let import_blind_shown = import_blind_files.len();
    let import_blind_truncated = import_blind_total > import_blind_shown;
    let mut payload = json!({
        "languages": languages.into_iter().collect::<Vec<_>>(),
        // Computed. See the derivation above, and `frameworks_computed` in
        // `meta` for the claim that goes with it: an empty list here means this
        // repository declares no routes any matcher recognises, not that
        // nothing looked.
        "frameworks": frameworks.into_iter().collect::<Vec<_>>(),
        // Computed from the repository inventory, which is the thing this
        // function was previously not handed. The old note was right about the
        // *extractions* — a `.lock` file matches no language spec, so
        // `is_indexable_source` excludes it and it never becomes an
        // `Extraction`, and a test command needs manifest contents rather than
        // manifest declarations — and wrong about the kernel: the repository
        // root is available here now, and `inventory::scan` reads both under a
        // depth cap, a directory cap and a per-file size cap.
        //
        // `tests/unit/test_cli_commands.py:91`'s rule survives the port: a bare
        // `pyproject.toml` is not evidence of uv, only `uv.lock` is. See
        // `inventory::package_managers` for the whole ported table.
        "package_managers": inventory.package_managers,
        "test_commands": inventory.test_commands,
        "important_files": lean.important_files,
        "files": files,
        "subsystems": subsystems,
        "auxiliary_areas": auxiliary_areas,
        "dependents": dependents,
        "dependents_total": dependents_total,
        // Caller-supplied when available, empty otherwise — the same rule the
        // code graph applies, from the same `FreshnessInfo`, so the two
        // artifacts cannot disagree about how fresh they are.
        "generated_head": freshness.generated_head(),
        "indexed_hash": freshness.stamped.indexed_hash.clone().unwrap_or_default(),
        "content_fingerprint": freshness
            .stamped
            .content_fingerprint
            .clone()
            .unwrap_or_default(),
        // Derived from the same `AnalysisSummary` `code_graph.json` renders as
        // `analysis_status`, because the two artifacts of one build must not
        // disagree about whether the graph settled. These were literals, and
        // `RepoMapper.map_is_stale`'s fail-closed branch
        // (`if bool(repo_map.get("graph_degraded")): return True`) could
        // therefore never fire: a map built from a partition that never
        // converged was accepted as healthy by `--if-stale`, `watch` and
        // `verify`.
        "graph_degraded": graph_degraded,
        "graph_degraded_reason": graph_degraded_reason,
        "entry_roots": lean.entry_roots,
        // Computed, not asserted empty. `code_graph.json` has always derived
        // this from the same `extractions` and `edges` this function already
        // receives; emitting `[]` here made the two artifacts contradict each
        // other, and read to a consumer as "nothing is unwired".
        "unwired_candidates": unwired_shown,
        "unwired_candidates_detailed": unwired_detailed_shown,
        // Files whose language has no import extractor in this build.
        //
        // `unwired_candidates` excludes them — they cannot answer "does
        // anything import this" — and used to publish only a count. A count
        // of 61 with an empty candidate list is how "we did not look" came
        // to read as "nothing is unwired". The paths are the work list.
        "import_blind_files": import_blind_files,
        // Source files discovery skipped for exceeding the size limit, with
        // their sizes: whatever they declared or called is in none of the
        // lists above. `null` when the generation did not record a walk —
        // "not measured", which an empty list would misstate.
        "over_limit_files": analysis.over_limit_files.as_ref().map(|files| json!({
            "count": files.len(),
            "files": files,
        })),
        // Computed since W1.1, from the strongly-connected-component pass
        // rather than from a BFS out of the entry roots. The distinction is the
        // whole reason this key could be filled in at all: a static BFS is
        // genuinely noisy for routers, dynamic imports and JSX — which is what
        // `liveness_unreachable_unreliable` was warning about — while this is
        // the much narrower claim that every symbol the file declares sits in a
        // component nothing outside reaches, over deterministic edges only,
        // with everything exported or wired already exempt.
        "unreachable_files": analysis.dead_clusters.unreachable_files,
        "unreachable_files_detailed": analysis.dead_clusters.resolved_unreachable_files(),
        "dead_symbol_candidates": dead_symbol_candidates,
        // The W2.1 figure, published where a consumer that already reads this
        // artifact can fence it. It was emitted only by `build --json`, which
        // the liveness ratchet does not run — so the metric built to be the
        // earliest signal that extraction regressed was unreachable from the
        // only check that would have ratcheted it.
        //
        // Here rather than on `status` because this payload and the lists above
        // are written from one `analysis`, in one generation. A consumer that
        // read the rate from a second command could pair a rate from one
        // generation with candidate lists from another and call the difference
        // a regression.
        "resolution_rate": analysis.resolution_rate,
        // No longer unconditional. It now means what its name says: the
        // reachability answer cannot be trusted, because the component pass
        // refused an oversized graph or because call coverage had a hole in it
        // and a missing edge into a component invalidates the whole finding.
        //
        // Four Python consumers suppress this key whenever the flag is set, so
        // leaving it hardcoded `true` while filling the key would have been the
        // worst of the three states: computed, published, and ignored.
        "liveness_unreachable_unreliable": analysis.dead_clusters.refused_oversized_graph
            || !matches!(analysis.status, AnalysisStatus::Ok),
        // One finding per abandoned cycle. Reported beside the single-symbol
        // list rather than inside it: a 40-symbol dead subsystem is one thing a
        // reader acts on, and forty entries would push real single-symbol
        // findings past the cap.
        //
        // `null` when the component pass refused an oversized graph. The flag
        // above says the *reachability* answer is untrustworthy; this key used
        // to publish the refusal's empty `clusters` as a computed result beside
        // it, which is the same fact stated two ways with opposite meanings.
        "dead_clusters": analysis.dead_clusters.reported_clusters(),
        "dead_clusters_truncated": analysis.dead_clusters.truncated_clusters,
        "dead_clusters_incomplete": analysis.dead_clusters.incomplete_reason(),
        "liveness_meta": {
            "engine": CONSUMER_MAP_ENGINE,
            "dead_symbol": {
                "shown": dead_symbol_candidates.len(),
                "total": dead_symbol_total,
                "truncated": dead_symbol_total > dead_symbol_candidates.len(),
                // Retained under its original name for readers that predate
                // the shown/total split; it has always meant the true total.
                "count": dead_symbol_total,
                // The tier the flat `dead_symbol_candidates` strings cannot
                // carry, kept as a per-tier census over both populations
                // rather than by reshaping the list: `RepoMap` declares
                // `dead_symbol_candidates: List[str]`
                // (`repo_mapper.py:134`), and six `model_validate` call sites
                // would raise on objects, taking the whole map with them.
                //
                // Two histograms, not one, because the pair is what proves the
                // truncation ranked before it cut: equal `extracted` counts
                // mean no confident finding fell off the end. `CLAUDE.md`
                // tells agents to act on `extracted` and treat `inferred` as
                // unconfirmed, so that is the number they need.
                "by_confidence": {
                    "shown": dead_by_confidence_shown,
                    "total": dead_by_confidence_total,
                },
            },
            // `entry_roots` is capped at ENTRY_ROOT_CAP to hold the token
            // budget, so `count` — which was the post-truncation length —
            // reported the cap as the total. `is_entry_root` in
            // `subsystem_map.py` reads the capped list, so every genuine entry
            // root sorting after the cap was answered `false`; `truncated`
            // is what lets a consumer tell that answer is not knowable here.
            "entry_roots": {
                "shown": lean.entry_roots.len(),
                "total": entry_root_total,
                "truncated": entry_root_total > lean.entry_roots.len(),
            },
            // The two peers `entry_roots` was disclosed without. Both lists are
            // cut — `subsystems` at `SUBSYSTEM_CAP`, `important_files` at
            // `IMPORTANT_FILE_CAP`, and both again by `generate_manifest`
            // popping entries to hold the byte budget — and until now the only
            // keys that mentioned either were the lists themselves. An agent is
            // told to navigate this repository by `subsystems`; a repository
            // with 400 of them and one with 20 handed it the same artifact.
            //
            // `shown` counts what was emitted, not what the cap admitted, so it
            // stays true through every later drop.
            "subsystems": {
                "shown": subsystems.len(),
                "total": subsystems_total,
                "truncated": subsystems_total > subsystems.len(),
                "dropped_no_area": subsystems_dropped_no_area,
                // The shown/total pair for the capped neighbour lists. The
                // *provenance* — whether this producer computes the field at
                // all — is one key and lives in `meta.devmap_rust` below,
                // where `code_graph.json` already keeps a producer's account of
                // its own run and where `subsystem_map.neighbors_established`
                // reads it. Two copies of one boolean in one artifact is the
                // shape that drifts.
                "neighbors_shown": sub_counters.neighbors_shown,
                "neighbors_total": sub_counters.neighbors_total,
                "neighbors_truncated": sub_counters.neighbors_total > sub_counters.neighbors_shown,
                // The same pair for the capped handoff lists, which come out of
                // the same sweep. Counted separately from the neighbour pair
                // because they cap different populations: an area with two
                // neighbours can reach them through fifty file pairs, so
                // `neighbors_truncated: false` says nothing about whether the
                // handoff lists are whole.
                "handoff_paths_shown": sub_counters.handoff_paths_shown,
                "handoff_paths_total": sub_counters.handoff_paths_total,
                "handoff_paths_truncated": sub_counters.handoff_paths_total > sub_counters.handoff_paths_shown,
                "boundary_surfaces_shown": sub_counters.boundary_surfaces_shown,
                "boundary_surfaces_total": sub_counters.boundary_surfaces_total,
                "boundary_surfaces_truncated": sub_counters.boundary_surfaces_total > sub_counters.boundary_surfaces_shown,
                // And for the role buckets, which are capped per role rather
                // than per subsystem. `role_file_counts` on each subsystem says
                // which role was cut; this pair says how much was cut overall,
                // so a reader can tell "these are samples" without walking
                // every subsystem to work it out.
                "role_files_shown": sub_counters.role_files_shown,
                "role_files_total": sub_counters.role_files_total,
                "role_files_truncated": sub_counters.role_files_total > sub_counters.role_files_shown,
                // Coupling edges whose endpoint named nothing this generation
                // indexed, so no area could be assigned to it. Zero on every
                // corpus measured; carried because "no neighbours" and "some
                // couplings could not be placed" are different answers. One
                // sweep feeds both fields, so this counts the rejects for both.
                "neighbors_endpoints_unresolved": unresolved_endpoints,
            },
            "auxiliary_areas": {
                "shown": auxiliary_areas.len(),
                "total": auxiliary_areas_total,
                "truncated": auxiliary_areas_total > auxiliary_areas.len(),
                "dropped_no_area": auxiliary_areas_dropped_no_area,
                "by_category": auxiliary_by_category_shown,
                "by_category_total": auxiliary_by_category_total,
                "neighbors_shown": aux_counters.neighbors_shown,
                "neighbors_total": aux_counters.neighbors_total,
                "neighbors_truncated": aux_counters.neighbors_total > aux_counters.neighbors_shown,
                "handoff_paths_shown": aux_counters.handoff_paths_shown,
                "handoff_paths_total": aux_counters.handoff_paths_total,
                "handoff_paths_truncated": aux_counters.handoff_paths_total > aux_counters.handoff_paths_shown,
                "role_files_shown": aux_counters.role_files_shown,
                "role_files_total": aux_counters.role_files_total,
                "role_files_truncated": aux_counters.role_files_total > aux_counters.role_files_shown,
            },
            "important_files": {
                "shown": lean.important_files.len(),
                "total": important_files_total,
                "truncated": important_files_total > lean.important_files.len(),
            },
            "unwired": {
                "shown": unwired_shown.len(),
                "total": unwired_total,
                "truncated": unwired_total > unwired_shown.len(),
                // `total` counts the population the filter left behind, so on
                // its own it is an honest number over a quietly narrowed set.
                // A file whose imports were never extracted cannot answer
                // "does anything import it", so it is excluded — and how many
                // were excluded travels with the count that would otherwise
                // read as the whole story.
                "excluded_coverage_loss": unwired_excluded,
                // A file whose language has no import extractor was never a
                // candidate to begin with. Published so a caller reading an
                // empty `unwired_candidates` list can tell "nothing is unwired"
                // from "we cannot see imports in this language at all".
                "excluded_import_blind": unwired_excluded_import_blind,
                "excluded_import_blind_files": unwired_excluded_import_blind_files,
                // Files that were never in the population at all — prose, data,
                // configuration, lockfiles, environment files — and files that
                // are code something outside the import graph reaches: an entry
                // root, a test, a fixture, a package marker, a tool config.
                //
                // Both were excluded before this key existed and neither was
                // counted, so an empty `unwired_candidates` could not be told
                // from a filter that had swallowed the repository. Additive:
                // every counter above keeps its meaning, and GitPulse's
                // `RepoMapUnwiredMeta` reads the new pair as optional.
                "excluded_not_code": unwired_excluded_not_code,
                // A bare count cannot tell "this repository is mostly
                // documentation" from "a lockfile is being parsed as code", and
                // those have different remedies.
                "excluded_not_code_reasons": unwired_excluded_not_code_reasons,
                "excluded_exempt": unwired_excluded_exempt,
                // A sub-count of `excluded_exempt`, not a peer of it. Kept
                // apart because no re-index can ever turn a `.tf` file into an
                // answerable question: the unit of use is its directory.
                "excluded_directory_unit": unwired_excluded_directory_unit,
            },
            "import_blind": {
                "shown": import_blind_shown,
                "total": import_blind_total,
                "truncated": import_blind_truncated,
            },
            "unavailable": unreachable_unavailable,
        },
        "map_engine": CONSUMER_MAP_ENGINE,
        "freshness": freshness,
        // This producer's account of its own run, under the key
        // `code_graph.json` already uses for the same purpose.
        //
        // `neighbors_computed` is the distinction `backend/go_orchestrator/repomap`
        // could not make and gave up on the field over: an empty
        // `subsystems[].neighbors` is what a repository with no coupling
        // produces *and* what a producer that stubs the field produces, and its
        // package doc says a consumer "cannot tell 'this repository has no
        // adjacent subsystems' from 'this producer does not compute the
        // field'". `subsystem_map.neighbors_established` reads exactly this
        // key; the counts that go with it are in
        // `liveness_meta.subsystems.neighbors_*`.
        // `handoff_paths_computed` is the same claim for the same reason, kept
        // as its own key rather than folded into the one above: the two fields
        // could be derived in different passes of this file's history, and a
        // single "subsystems_computed" boolean would let a reader vouch for a
        // field nothing had computed yet. `subsystem_map.handoff_paths_established`
        // reads exactly this key; its counts are in
        // `liveness_meta.subsystems.handoff_paths_*`.
        "meta": {
            "devmap_rust": {
                "neighbors_computed": true,
                "handoff_paths_computed": true,
                "boundary_surfaces_computed": true,
                // `role_files` was `{}` for every subsystem and `files[].kind`
                // was the constant `"code"`, so both carried the same defect:
                // a consumer could not tell an answer from an unimplemented
                // field. One key each, for the same reason the two above are
                // separate — they were derived in different passes, and a
                // single boolean would let a reader vouch for a field nothing
                // had computed yet.
                "role_files_computed": true,
                "file_kinds_computed": true,
                // The eight fields that shipped in every response at the same
                // constant value with nothing saying whether anyone had looked.
                // One key each, on the rule established above: a single
                // "extras_computed" boolean would let a reader vouch for seven
                // fields on the evidence of one.
                //
                // `true` means this producer derived the value and an empty
                // result is the answer. `false` means it emitted a constant —
                // the field is still there because its readers index it
                // directly, but nothing computed it.
                "frameworks_computed": true,
                "subsystem_summaries_computed": true,
                // Both read from the repository inventory rather than from the
                // extractions. `true` here means the walk ran and the lists
                // above are its answer, empty or not; `false` means no
                // repository root reached this writer and
                // `inventory_unavailable_reason` says so.
                "package_managers_computed": inventory.computed,
                "test_commands_computed": inventory.computed,
                // What the inventory could not read, never silently dropped: a
                // manifest past the size cap is named here, and its *contents*
                // therefore contributed no command even though its existence
                // still contributed a manager.
                "inventory_refused_oversize": inventory.refused_oversize,
                // The other half of the same promise: a manifest that existed
                // and could not be read at all — permissions, encoding, a file
                // that stopped being one — with the reason. Its *existence*
                // still contributed a package manager above, so without this a
                // reader sees npm and no scripts, which is what a `package.json`
                // with an empty `scripts` block also produces.
                "inventory_unreadable": inventory.unreadable,
                // Whether a walk bound stopped the search before the tree ran
                // out. `true` makes both lists a lower bound rather than the
                // repository's full set.
                "inventory_walk_truncated": inventory.walk_truncated,
            "inventory_complete": inventory.is_complete(),
            "inventory_source": inventory.source,
            "inventory_entries_examined": inventory.entries_examined,
            "inventory_files_total": inventory.files_total,
            "inventory_unreadable_count": inventory.unreadable_count,
                "inventory_directories_visited": inventory.directories_visited,
                "inventory_unavailable_reason": inventory.unavailable_reason,
                // Paths of files this build cannot see imports for. `true`
                // means the list above is the answer, empty or not.
                "import_blind_files_computed": true,
                // Non-production supporting directories (benchmarks, hidden
                // configs, probes, vendored trees, fuzzers, tests) partitioned
                // out of `subsystems` into `auxiliary_areas`.
                "auxiliary_areas_computed": true,
            },
        },
    });
    if let Some(capped_from) = inventory_capped_from {
        if let Some(rust_meta) = payload
            .pointer_mut("/meta/devmap_rust")
            .and_then(serde_json::Value::as_object_mut)
        {
            rust_meta.insert("inventory_capped_from".to_string(), json!(capped_from));
        }
    }
    // Compact, not pretty. This artifact is not read by a person: it is the
    // file the agent guides instruct an agent to open before searching, and on
    // this repository indentation and newlines were 22% of it — 23,000 tokens
    // of whitespace in a 105,000-token file.
    //
    // It is not, however, evicting content: the *lean* manifest that feeds this
    // one is separately budgeted at 8,000 bytes and measures 5,524 pretty, so
    // nothing was being dropped to make room for the formatting. This is a size
    // win, not a recovery — `code_graph.json` was compacted for the same reason
    // earlier in this pass.
    serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(all(test, feature = "parse"))]
mod wire_format_tests {
    use super::*;
    use devmap_extract::extract_file;

    fn manifest_json() -> String {
        let extractions = vec![
            extract_file("src/a.py", "def one():\n    return 1\n"),
            extract_file("src/b.py", "def two():\n    return 2\n"),
        ];
        let analysis = AnalysisSummary {
            // No discovery step ran over this hand-built corpus, so there is no
            // refusal count to report. `None` says that; `0` would claim a walk.
            discovery_refused_files: None,
            total_files: 2,
            total_symbols: 2,
            total_edges: 0,
            dead_symbols: Vec::new(),
            communities: Vec::new(),
            status: AnalysisStatus::Ok,
            unresolved_calls: 0,
            clone_coverage: Default::default(),
            // Fields this fixture does not exercise. Spread rather than
            // enumerated so a new analysis field does not break every test
            // literal in the workspace; the one production construction in
            // `analyze()` still names every field exhaustively.
            ..Default::default()
        };
        let freshness = FreshnessInfo::new("head".into(), 1, 0);
        let (_, json) = generate_manifest_with_edges(&extractions, &analysis, freshness, &[], None);
        json
    }

    /// The artifact agents are told to open must not spend a quarter of itself
    /// on indentation. Measured on this repository, pretty-printing was 22% of
    /// `repo_map.json`; with the constant `summary` field it came to 26.2%,
    /// 27,578 tokens.
    #[test]
    fn the_consumer_manifest_is_not_pretty_printed() {
        let json = manifest_json();
        assert!(
            !json.contains("\n  \""),
            "the consumer manifest is indented; this is a file for a machine to \
             read and the whitespace is a fifth of it"
        );
        // Still valid JSON, and still the schema consumers index into.
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        for key in [
            "files",
            "dependents",
            "subsystems",
            "entry_roots",
            "map_engine",
        ] {
            assert!(parsed.get(key).is_some(), "consumer key {key} disappeared");
        }
    }

    /// `summary` was emitted as a constant empty string on every file entry.
    /// Nothing read it. Subsystems keep theirs, because the visualizer indexes
    /// it directly and would raise on its absence.
    #[test]
    fn file_entries_carry_no_constant_summary_but_subsystems_keep_theirs() {
        let parsed: serde_json::Value = serde_json::from_str(&manifest_json()).unwrap();
        let files = parsed["files"].as_array().expect("files is an array");
        assert!(!files.is_empty(), "fixture produced no files");
        for file in files {
            assert!(
                file.get("summary").is_none(),
                "a constant empty summary is back on file entries: {file}"
            );
            for key in ["path", "area", "kind", "language"] {
                assert!(file.get(key).is_some(), "file entry lost {key}: {file}");
            }
        }
        for subsystem in parsed["subsystems"].as_array().unwrap_or(&Vec::new()) {
            assert!(
                subsystem.get("summary").is_some(),
                "subsystem summary was removed; map_viz.py indexes it directly"
            );
        }
    }
}

/// How many neighbours one subsystem may name.
///
/// A cap, because `area_for_path` falls back to a file's own parent directory
/// when no subsystem prefix matches it, so a repository with a wide flat tree
/// can couple one area to hundreds. What is cut is reported beside it.
const SUBSYSTEM_NEIGHBOR_CAP: usize = 32;

/// How many handoff pairs one subsystem may name.
///
/// Half the neighbour cap because each entry costs about four times as much:
/// a neighbour is one area name, a handoff is two full repository paths joined
/// by an arrow. The artifact is written compact precisely because it is the
/// file an agent opens before searching, so the field has to buy its bytes —
/// and the readers already show far fewer than this (`prompt_builder` prints
/// the first four). What the cap cuts is reported beside it.
const SUBSYSTEM_HANDOFF_CAP: usize = 16;

/// Examples per role bucket.
///
/// The buckets are a **capped sample for orientation, never an inventory**:
/// `role_files["tests"]` naming four files does not mean the subsystem has four
/// tests. `role_file_counts` carries the real total beside them so a reader can
/// tell a small subsystem from a truncated one, and a consumer that needs
/// completeness goes to `files`. Four is the retired Python writer's figure,
/// kept so the two producers' artifacts stay comparable.
const SUBSYSTEM_ROLE_FILE_CAP: usize = 4;

/// Key exported symbols surfaced per subsystem for orientation.
const SUBSYSTEM_KEY_EXPORT_CAP: usize = 5;

/// Top exported symbols cited inline inside `subsystems[].summary`.
const SUBSYSTEM_SUMMARY_EXPORT_CAP: usize = 3;

/// Top non-other roles cited inline inside `subsystems[].summary`.
const SUBSYSTEM_SUMMARY_ROLE_CAP: usize = 4;

/// Path-based role hints paired with structural AST, wiring, `file_kind`, and
/// graph-edge signals in [`classify_file_role`].
///
/// An empty suffix list means the rule does not care about the extension.
type RoleRule = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);
const GENERIC_ROLE_RULES: &[RoleRule] = &[
    (
        "migrations",
        &[],
        &["/migrations/", "/migrate", "migration_"],
    ),
    (
        "entry",
        &[],
        &[
            "/main.",
            "/index.",
            "/__main__.",
            "/app.",
            "/server.",
            "/cmd/",
        ],
    ),
    (
        "api",
        &[],
        &[
            "/router",
            "/routes",
            "/handler",
            "/controller",
            "/api/",
            "/endpoints",
        ],
    ),
    (
        "models",
        &[],
        &["/model", "/schema", "/types.", "/entities", ".proto"],
    ),
    (
        "services",
        &[],
        &[
            "/service",
            "/client",
            "/provider",
            "/adapter",
            "/repository",
        ],
    ),
    (
        "config",
        &["yaml", "yml", "toml", "ini", "env"],
        &["/config", ".config.", "settings"],
    ),
    ("docs", &["md", "rst", "adoc"], &["/docs/"]),
];

fn matches_path_role(role_name: &str, lowered: &str, suffix: &str) -> bool {
    GENERIC_ROLE_RULES
        .iter()
        .find(|(role, _, _)| *role == role_name)
        .is_some_and(|(_, suffixes, tokens)| {
            (suffixes.is_empty() || suffixes.contains(&suffix))
                && tokens.iter().any(|token| lowered.contains(token))
        })
}

/// Rank area names by edge count descending, then lexicographically by name,
/// and cap to `limit`.
fn ranked_area_names(counts: Option<&BTreeMap<String, usize>>, limit: usize) -> Vec<&str> {
    let mut ranked: Vec<(&String, &usize)> =
        counts.map(|map| map.iter().collect()).unwrap_or_default();
    ranked.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
    ranked
        .into_iter()
        .take(limit)
        .map(|(name, _)| name.as_str())
        .collect()
}

/// Effective language label for an extraction, matching the rule used in
/// `files[].language`.
fn extraction_language(ext: &Extraction) -> &str {
    if ext.language == "c" {
        devmap_extract::model::code_language_of(&ext.language, &ext.engine)
    } else {
        ext.language.as_str()
    }
}

/// The lowercased extension of a path, without the dot; `""` when it has none.
fn path_suffix(lower_name: &str) -> &str {
    match lower_name.rsplit_once('.') {
        // A dotfile such as `.env` has no stem, so the whole name is the
        // extension by this rule — which is what the role table's `env` entry
        // expects.
        Some((_, suffix)) => suffix,
        None => "",
    }
}

/// What kind of thing a file is, for `files[].kind`.
///
/// This was the literal `"code"` for every entry — 1,417 of 1,417 on this
/// repository, including 108 markdown files and `README.md`, which the same
/// record already labelled `language: markdown`. A constant is not a
/// classification, and the wiki renders this field per file.
///
/// The vocabulary is the retired Python writer's `_kind_for_file`. **One rule
/// is deliberately wider than its ancestor:** that version only looked at the
/// *top-level* directory for `tests`/`docs`, which was sound when the Python
/// engine mapped `src/devcouncil` alone. This kernel maps the whole repository,
/// where every test directory is nested — `rust/devmap-*/tests/`,
/// `backend/go_orchestrator/**`, `benchmarks/` — so a top-only check classifies
/// none of them. Any path segment counts here.
fn file_kind(path: &str, language: &str) -> &'static str {
    if devmap_extract::languages::is_test_path(path) {
        return "test";
    }
    let normalized = path.replace('\\', "/");
    let lowered = normalized.to_ascii_lowercase();
    let lower_name = lowered.rsplit('/').next().unwrap_or(&lowered);

    let in_doc_dir = lowered
        .split('/')
        .any(|segment| matches!(segment, "docs" | "doc"));
    if in_doc_dir {
        return "doc";
    }
    match path_suffix(lower_name) {
        "md" | "markdown" | "rst" | "adoc" => "doc",
        // Static markup stays `file` rather than `module`: it is labelled in
        // `language` via the markup overlay but excluded from the code
        // extensions, so it must not read as a source module.
        "html" | "htm" => "file",
        "yaml" | "yml" | "toml" | "json" | "ini" | "cfg" => "config",
        "sh" | "ps1" | "bat" => "script",
        "sqlite" | "db" => "database",
        _ if lower_name == "__init__.py" => "package",
        _ if !language.is_empty() && language != "unknown" => "module",
        _ => "file",
    }
}

/// Deterministic architectural layer derived from entry roots and directed
/// area coupling (`entry`, `orchestration`, `domain`, `foundation`, or
/// `isolated`).
fn subsystem_layer(has_entry_root: bool, fan_in: usize, fan_out: usize) -> &'static str {
    if has_entry_root && fan_in == 0 {
        return "entry";
    }
    if fan_in == 0 && fan_out == 0 {
        return "isolated";
    }
    if fan_in > 0 && (fan_out == 0 || fan_in >= fan_out * 2) {
        return "foundation";
    }
    if fan_out > fan_in {
        return "orchestration";
    }
    "domain"
}

/// Top exported symbols declared in non-test files of a subsystem.
///
/// Ranked deterministically by export status (explicitly exported symbols
/// first, with top-level non-underscore declarations as fallback for languages
/// like Python that only set `is_exported` when `__all__` is present),
/// symbol-kind tier (types first, then functions/macros/routes, then methods),
/// and lexicographically by symbol name, deduplicated and capped at
/// [`SUBSYSTEM_KEY_EXPORT_CAP`].
fn subsystem_key_exports(
    area_files: &[&str],
    extractions_by_path: &BTreeMap<&str, &Extraction>,
) -> Vec<String> {
    let mut exported: BTreeSet<(u8, &str)> = BTreeSet::new();
    let mut fallback: BTreeSet<(u8, &str)> = BTreeSet::new();
    for path in area_files {
        if devmap_extract::languages::is_test_path(path) {
            continue;
        }
        let Some(ext) = extractions_by_path.get(*path) else {
            continue;
        };
        if ext
            .wiring
            .iter()
            .any(|w| matches!(w.kind, WiringKind::TestFile | WiringKind::Fixture))
        {
            continue;
        }
        for sym in &ext.symbols {
            if sym.name.is_empty() {
                continue;
            }
            let tier = match sym.kind {
                SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Interface
                | SymbolKind::Trait
                | SymbolKind::Class => 0,
                SymbolKind::Function
                | SymbolKind::Macro
                | SymbolKind::Route
                | SymbolKind::Endpoint => 1,
                SymbolKind::Method => 2,
                _ => continue,
            };
            if sym.is_exported {
                exported.insert((tier, sym.name.as_str()));
            } else if !sym.name.starts_with('_') && tier <= 1 {
                fallback.insert((tier, sym.name.as_str()));
            }
        }
    }
    let ranked = if exported.is_empty() {
        fallback
    } else {
        exported
    };
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut exports = Vec::new();
    for (_, name) in ranked {
        if seen.insert(name) {
            exports.push(name.to_string());
            if exports.len() >= SUBSYSTEM_KEY_EXPORT_CAP {
                break;
            }
        }
    }
    exports
}

/// One subsystem described strictly from verified graph facts: architectural
/// layer, file and language composition, top non-other roles, key exported
/// symbols, and directed coupling counts.
///
/// Keeps the leading `"{area}: "` prefix so downstream summary strippers
/// (`code-map`'s `summaryWithoutArea`) continue to work unchanged.
///
/// Deterministic by construction (R4): every input is a sorted map or slice,
/// and all ties are broken lexicographically.
#[allow(clippy::too_many_arguments)]
fn subsystem_summary(
    area: &str,
    layer: &str,
    area_files: &[&str],
    role_counts: &BTreeMap<&'static str, usize>,
    key_exports: &[String],
    fan_out: usize,
    fan_in: usize,
    extractions_by_path: &BTreeMap<&str, &Extraction>,
) -> String {
    let file_count = area_files.len();
    let mut by_language: BTreeMap<&str, usize> = BTreeMap::new();
    for path in area_files {
        if let Some(ext) = extractions_by_path.get(*path) {
            let lang = extraction_language(ext);
            if !lang.is_empty() && lang != "unknown" {
                *by_language.entry(lang).or_insert(0) += 1;
            }
        }
    }
    let mut ranked: Vec<(&&str, &usize)> = by_language.iter().collect();
    ranked.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));

    let mut summary = format!(
        "{area}: {layer} layer, {file_count} file{}",
        if file_count == 1 { "" } else { "s" }
    );
    match ranked.len() {
        0 => {}
        1 => summary.push_str(&format!(", {}", ranked[0].0)),
        _ => {
            // The top three by file count. "mostly" is a claim about rank, not
            // a majority, and the cap is why: naming every language of a
            // 400-file area would be an inventory, not a summary.
            let named: Vec<&str> = ranked.iter().take(3).map(|(name, _)| **name).collect();
            summary.push_str(&format!(", mostly {}", named.join(", ")));
        }
    }
    // Top non-other roles by count descending, then role name ascending.
    let mut ranked_roles: Vec<(&&'static str, &usize)> = role_counts
        .iter()
        .filter(|(role, count)| **role != "other" && **count > 0)
        .collect();
    ranked_roles.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
    let roles: Vec<String> = ranked_roles
        .into_iter()
        .take(SUBSYSTEM_SUMMARY_ROLE_CAP)
        .map(|(role, count)| format!("{count} {role}"))
        .collect();
    if !roles.is_empty() {
        summary.push_str(&format!(" ({})", roles.join(", ")));
    }
    if !key_exports.is_empty() {
        let top_exports: Vec<&str> = key_exports
            .iter()
            .take(SUBSYSTEM_SUMMARY_EXPORT_CAP)
            .map(String::as_str)
            .collect();
        summary.push_str(&format!("; exports: {}", top_exports.join(", ")));
    }
    summary.push_str(&format!("; depends on {fan_out}, depended on by {fan_in}"));
    summary
}

/// Deterministic multi-signal role classifier for one file inside a subsystem.
///
/// Ordered most-specific first so every file lands in exactly one bucket:
/// 1. `tests` (path rule or `TestFile`/`Fixture` wiring)
/// 2. `migrations` (path rule)
/// 3. Non-code `file_kind` alignment (`docs`, `config`, `scripts`, `database`)
/// 4. `entry` (entry wiring excluding `FrameworkDecorator`-only and test-harness
///    `RuntimeEntryPoint`, or `entry` path rule)
/// 5. `api` (routes, `Route`/`Endpoint`/`EventSubscriber` symbols,
///    `FrameworkDecorator` wiring, or `api` path rule)
/// 6. `ui` (`MarkupAnchor`/`StyleRule` symbols or static markup/stylesheet code)
/// 7. `models` (majority type declarations or `models` path rule)
/// 8. `services` (`services` path rule or coordinating calls to 2+ external
///    subsystems over `extracted` `ResolvedEdge`s)
/// 9. `core` (source module exporting functions, methods, or macros)
/// 10. `other` (files without structural signals)
fn classify_file_role(
    path: &str,
    lowered: &str,
    ext: Option<&Extraction>,
    external_call_areas: &BTreeMap<&str, BTreeSet<String>>,
) -> &'static str {
    if devmap_extract::languages::is_test_path(path)
        || ext.is_some_and(|e| {
            e.wiring
                .iter()
                .any(|w| matches!(w.kind, WiringKind::TestFile | WiringKind::Fixture))
        })
    {
        return "tests";
    }

    let lower_name = lowered.rsplit('/').next().unwrap_or("");
    let suffix = path_suffix(lower_name);

    if matches_path_role("migrations", lowered, suffix) {
        return "migrations";
    }

    let lang = ext.map(extraction_language).unwrap_or("");
    match file_kind(path, lang) {
        "doc" => return "docs",
        "config" => return "config",
        "script" => return "scripts",
        "database" => return "database",
        _ => {}
    }
    if matches_path_role("config", lowered, suffix) {
        return "config";
    }
    if matches_path_role("docs", lowered, suffix) {
        return "docs";
    }

    // Entry: entry roots (excluding `FrameworkDecorator`-only files, which
    // classify as `api`), launchers, non-test-harness runtime entry points,
    // config entry points, or entry path rules.
    let has_entry_wiring = ext.is_some_and(|e| {
        e.wiring.iter().any(|w| match w.kind {
            WiringKind::ScriptEntry
            | WiringKind::TargetRoot
            | WiringKind::ToolConfig
            | WiringKind::Launcher
            | WiringKind::ConfigEntryPoint => true,
            WiringKind::RuntimeEntryPoint => {
                !devmap_extract::wiring::is_test_harness_reason(&w.details)
            }
            _ => false,
        })
    });
    if has_entry_wiring || matches_path_role("entry", lowered, suffix) {
        return "entry";
    }

    // API: declared routes, route/endpoint/subscriber symbols, framework
    // decorator wiring, or api path rules.
    let has_api_signal = ext.is_some_and(|e| {
        !e.routes.is_empty()
            || e.symbols.iter().any(|s| {
                matches!(
                    s.kind,
                    SymbolKind::Route | SymbolKind::Endpoint | SymbolKind::EventSubscriber
                )
            })
            || e.wiring
                .iter()
                .any(|w| w.kind == WiringKind::FrameworkDecorator)
    });
    if has_api_signal || matches_path_role("api", lowered, suffix) {
        return "api";
    }

    // UI: markup anchors, stylesheet rules, or static markup / stylesheet code.
    let has_ui_signal = ext.is_some_and(|e| {
        e.symbols
            .iter()
            .any(|s| matches!(s.kind, SymbolKind::MarkupAnchor | SymbolKind::StyleRule))
    }) || matches!(suffix, "html" | "htm" | "css" | "scss" | "sass" | "less")
        || matches!(lang, "html" | "css" | "scss" | "sass" | "less");
    if has_ui_signal {
        return "ui";
    }

    // Models: type declarations form the majority of declared symbols, or
    // path matches the models rule.
    let has_majority_types = ext.is_some_and(|e| {
        let mut type_count = 0usize;
        let mut callable_count = 0usize;
        for s in &e.symbols {
            match s.kind {
                SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Interface
                | SymbolKind::Trait
                | SymbolKind::Class => type_count += 1,
                SymbolKind::Function
                | SymbolKind::Method
                | SymbolKind::Macro
                | SymbolKind::Route
                | SymbolKind::Endpoint
                | SymbolKind::EventSubscriber => callable_count += 1,
                _ => {}
            }
        }
        type_count > 0 && type_count * 2 > type_count + callable_count
    });
    if has_majority_types || matches_path_role("models", lowered, suffix) {
        return "models";
    }

    // Services: path matches the services rule or the module coordinates calls
    // to multiple external subsystems through resolved edges.
    let coordinates_external_subsystems = external_call_areas
        .get(path)
        .is_some_and(|targets| targets.len() >= 2);
    if coordinates_external_subsystems || matches_path_role("services", lowered, suffix) {
        return "services";
    }

    // Core: remaining source modules that declare exported (or public-by-convention)
    // functions, methods, or macros.
    let exports_callable = ext.is_some_and(|e| {
        e.symbols.iter().any(|s| {
            matches!(
                s.kind,
                SymbolKind::Function | SymbolKind::Method | SymbolKind::Macro
            ) && (s.is_exported || !s.name.starts_with('_'))
        }) || (!e.exports.is_empty()
            && e.symbols.iter().any(|s| {
                matches!(
                    s.kind,
                    SymbolKind::Function | SymbolKind::Method | SymbolKind::Macro
                )
            }))
    });
    if exports_callable {
        return "core";
    }

    "other"
}

/// Bucket one subsystem's files by the role they play, with the real totals.
///
/// The sample and the counts are produced in one pass so they can never
/// disagree about what was matched: a file that matched a role is counted and
/// marked used even when it lost the cap, so `other` holds only genuinely
/// unclassified files.
///
/// **`other` is always emitted when anything is left over, even if no rule
/// matched at all.** The retired writer returned `{}` in that case, which
/// reintroduces exactly the ambiguity this field is being fixed to remove — an
/// area the map emits has files under it by construction, so it always has an
/// answer, and "these files play no role I recognise" is one.
fn role_buckets<'paths>(
    area_files: &[&'paths str],
    lowered_paths: &BTreeMap<&'paths str, String>,
    extractions_by_path: &BTreeMap<&'paths str, &Extraction>,
    external_call_areas: &BTreeMap<&str, BTreeSet<String>>,
) -> (
    BTreeMap<&'static str, Vec<String>>,
    BTreeMap<&'static str, usize>,
) {
    let mut by_role: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut unclaimed: Vec<&str> = Vec::new();

    for path in area_files {
        // Normalized once for the whole generation, not once per area. Areas
        // nest — `src/devcouncil` and `src/devcouncil/cli` both claim
        // `src/devcouncil/cli/main.py` — so a per-area normalization pays for
        // the deepest file as many times as it has ancestors.
        let Some(lowered) = lowered_paths.get(*path) else {
            // Unreachable while the table is built from the same `file_paths`
            // this slice is filtered from, but a file whose role could not be
            // *asked* must not disappear from the counts as well — that is a
            // silent undercount wearing the same shape as "nothing matched".
            unclaimed.push(path);
            continue;
        };
        let ext = extractions_by_path.get(*path).copied();
        let role = classify_file_role(path, lowered, ext, external_call_areas);
        if role == "other" {
            unclaimed.push(path);
        } else {
            let bucket = by_role.entry(role).or_default();
            if bucket.len() < SUBSYSTEM_ROLE_FILE_CAP {
                bucket.push((*path).to_string());
            }
            *counts.entry(role).or_default() += 1;
        }
    }

    if !unclaimed.is_empty() {
        by_role.insert(
            "other",
            unclaimed
                .iter()
                .take(SUBSYSTEM_ROLE_FILE_CAP)
                .map(|path| (*path).to_string())
                .collect(),
        );
        counts.insert("other", unclaimed.len());
    }
    (by_role, counts)
}

/// One sweep's account of how the generation's areas couple.
///
/// All fields come from the same pass over the same filtered edges so they can
/// never contradict each other: `adjacency` is the relation made symmetric and
/// projected onto area names, `depends_on` and `depended_by` keep the directed
/// fan-out and fan-in, `handoffs` keeps file-pair granularity, and
/// `external_call_areas` tracks cross-subsystem call fan-out per source file.
struct AreaCoupling<'edges> {
    /// area -> coupled area -> how many edges run between them, both ways.
    adjacency: BTreeMap<String, BTreeMap<String, usize>>,
    /// area -> target area -> how many directed coupling edges leave `area`.
    depends_on: BTreeMap<String, BTreeMap<String, usize>>,
    /// area -> source area -> how many directed coupling edges enter `area`.
    depended_by: BTreeMap<String, BTreeMap<String, usize>>,
    /// area -> ordered (source file, target file) -> how many edges leave this
    /// area through that pair. Keys borrow from `edges` rather than allocating:
    /// a generation has hundreds of thousands of edges, and the same handful of
    /// paths appear in most of them.
    handoffs: BTreeMap<String, BTreeMap<(&'edges str, &'edges str), usize>>,
    /// area -> (source file, target file) -> resolved target area name.
    handoff_targets: BTreeMap<String, BTreeMap<(&'edges str, &'edges str), String>>,
    /// source file -> distinct external target areas called via `EdgeKind::Calls`.
    external_call_areas: BTreeMap<&'edges str, BTreeSet<String>>,
    /// Subset of `handoffs` pairs that were projected through a shared
    /// synthetic contract boundary node, prioritized when capping handoffs.
    contract_handoffs: BTreeMap<String, BTreeSet<(&'edges str, &'edges str)>>,
    /// target area -> target file -> distinct external caller files.
    cross_area_inbound: BTreeMap<String, BTreeMap<&'edges str, BTreeSet<&'edges str>>>,
    /// target file -> distinct inbound coupling caller files (internal + external).
    inbound_callers: BTreeMap<&'edges str, BTreeSet<&'edges str>>,
    /// Coupling edges with an endpoint this generation could place in no area.
    unresolved_endpoints: usize,
}

/// Whether an edge kind means one area actually depends on another.
///
/// Named rather than inlined because the same set has to hold in
/// `backend/go_orchestrator/repomap`'s `couplingKinds`, and a bare `matches!`
/// in the middle of a loop is not a thing the other implementation can be
/// pointed at. The two are one relation computed twice; the list has to be
/// somewhere a reader of either can find.
///
/// The dependency half:
///
/// - `Calls` and `References` — one area's code reaches the other's.
/// - `Imports` — the file-granular form of the same.
/// - `Extends` and `Implements` (`inherits`/`implements` in the graph) — the
///   *strongest* coupling there is. A subclass cannot be understood, changed,
///   or compiled without its base, which is more binding than any call. These
///   were omitted while the weaker relations were admitted, and the omission
///   is not evenly distributed: imports are absent entirely in 24 of the 35
///   languages the extractor handles, among them Java, C#, Swift, Kotlin and
///   Scala, where inheritance is the primary way one area binds to another.
///   Measured on a two-file Ruby corpus with no `require_relative`, the
///   inheritance edge is the *only* edge between the two areas.
/// - `HandlesRoute` (`routes_to`) — a route node and the handler it dispatches
///   to. When the handler lives outside the file that declares the route, this
///   is the only edge that says the two are bound.
///
/// The structural half stays out. `Contains`, `Defines` and `MemberOf` are
/// relations inside one file and say nothing about one area depending on
/// another; admitting them would make the neighbour rule vacuous rather than
/// more honest.
///
/// The remaining kinds are deliberately not listed. `Instantiates`,
/// `SubscribesTo`, `Registers`, `DependsOn` and `TaintFlow` are each
/// arguably a coupling, but this relation is read by a write gate to *widen* what a task
/// may touch, and each one needs its own evidence that it is a dependency and
/// not a coincidence before it earns that. `WiredTo` carries deterministic
/// cross-language seam edges (process spawns, embedded asset bundles, and
/// static HTTP route-to-client bindings) and is admitted at `extracted`
/// confidence so polyglot subsystems connect in `neighbors` and
/// `handoff_paths`.
pub(crate) fn is_area_coupling(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Calls
            | EdgeKind::References
            | EdgeKind::Imports
            | EdgeKind::Extends
            | EdgeKind::Implements
            | EdgeKind::HandlesRoute
            | EdgeKind::WiredTo
    )
}

fn is_contract_node(endpoint: &str) -> bool {
    endpoint.starts_with(devmap_resolve::resolver::CONTRACT_NODE_PREFIX)
}

/// Whether `edge` is a coupling edge admitted into area adjacency:
/// standard code-coupling edges from [`is_area_coupling`], plus
/// `EdgeKind::DependsOn` edges targeting a synthetic contract boundary node.
fn is_area_coupling_edge(edge: &ResolvedEdge) -> bool {
    is_area_coupling(edge.edge_kind)
        || (edge.edge_kind == EdgeKind::DependsOn && is_contract_node(&edge.target_file))
}

/// Which areas are coupled, and how strongly, from the generation's own edges.
///
/// The same derivation `backend/go_orchestrator/repomap` performs, deliberately:
/// that package gave up on `subsystems[].neighbors` because this writer emitted
/// a literal `[]`, and two implementations of one relation are how the map and
/// its readers come to disagree about repository structure. If the two must
/// coexist they must at least compute the same thing.
///
/// - Only the kinds [`is_area_coupling`] admits couple two areas — the call,
///   reference and import relations, plus inheritance, interface
///   implementation and route dispatch. `contains`, `defines` and `member_of`
///   are structural relations inside a file and say nothing about one area
///   depending on another.
/// - Only edges at `extracted` confidence. An `ambiguous` edge is a resolution
///   the analyser explicitly declined to make, and this relation is read by the
///   write gate to *widen* what a task may touch — a scope decision resting on
///   a guess is the opposite of evidence. Measured on this repository by the Go
///   side: ambiguous edges account for 288 of 431 linked area pairs, so
///   admitting them roughly triples the neighbourhood.
/// - Symmetric: a reference in one direction is a coupling in both.
///
/// Areas are resolved the way `subsystem_map.area_for_path` resolves them — the
/// longest declared subsystem area that prefixes the file, else the file's own
/// parent directory — because a relation keyed by a vocabulary the lookup does
/// not use is an empty relation with extra steps. That exact mismatch
/// (`community-4` against a directory path) is why the field joined nothing
/// before it was a literal.
/// Returns the adjacency, the directed file-pair handoffs, and the number of
/// coupling edges whose endpoint could not be placed in any area.
fn area_adjacency<'edges>(
    lookup_areas: &[String],
    file_paths: &BTreeSet<&str>,
    edges: &'edges [ResolvedEdge],
    packages: Option<&devmap_extract::PackageManifestSet>,
) -> AreaCoupling<'edges> {
    // Not every endpoint is a file. The resolver emits a synthetic node for
    // each Go package (`package:<dir>/<pkg>`) and points the package's imports
    // at it, so `backend/.../dcgrep` came out coupled to both
    // `backend/go_orchestrator/internal/proc` and
    // `package:backend/go_orchestrator/internal/proc` — the same coupling
    // twice, once in a vocabulary `area_for_path` can never produce, spending a
    // slot of the cap to say it.
    //
    // Resolved through the graph rather than by knowing how the node is spelled:
    // each file of a package carries a `MemberOf` edge to its package node, so
    // the node's own area is the area of any member. A generation this reads
    // holds those edges by construction.
    let mut member_file: BTreeMap<&str, &str> = BTreeMap::new();
    // Synthetic contract boundary nodes (`contract:<repo-relative-path>`)
    // connect producers and consumers across languages via two-hop paths:
    // `file_a --DependsOn--> contract:<path> <--DependsOn-- file_b`.
    // Collect concrete indexed member files per contract node so we can
    // project two-hop couplings onto real areas and concrete `handoff_paths`
    // without ever exposing raw `contract:` prefixes in `neighbors`.
    let mut contract_members: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for edge in edges {
        if edge.edge_kind == EdgeKind::MemberOf
            && !file_paths.contains(edge.target_file.as_str())
            && file_paths.contains(edge.source_file.as_str())
        {
            member_file
                .entry(edge.target_file.as_str())
                .and_modify(|existing| {
                    // Prefer a production member over a test member when a
                    // package contains both, so production imports of the
                    // package are neither dropped nor attributed to a test file.
                    if devmap_extract::languages::is_test_path(existing)
                        && !devmap_extract::languages::is_test_path(edge.source_file.as_str())
                    {
                        *existing = edge.source_file.as_str();
                    }
                })
                .or_insert(edge.source_file.as_str());
        } else if edge.edge_kind == EdgeKind::DependsOn
            && is_contract_node(&edge.target_file)
            && crate::code_graph::confidence_label(edge.confidence.0) == "extracted"
            && file_paths.contains(edge.source_file.as_str())
            && !devmap_extract::languages::is_test_path(edge.source_file.as_str())
        {
            contract_members
                .entry(edge.target_file.as_str())
                .or_default()
                .insert(edge.source_file.as_str());
        }
    }
    // One memo for the sweep. A generation has thousands of files and hundreds
    // of thousands of edges, so resolving the area per edge would repeat the
    // prefix scan 271,000 times on the benchmark corpus. Keyed by an owned
    // string: the map outlives each edge's borrow, and the miss path allocates
    // once per distinct endpoint rather than once per edge.
    let mut area_of: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut adjacency: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut depends_on: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut depended_by: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut handoffs: BTreeMap<String, BTreeMap<(&str, &str), usize>> = BTreeMap::new();
    let mut handoff_targets: BTreeMap<String, BTreeMap<(&str, &str), String>> = BTreeMap::new();
    let mut external_call_areas: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut contract_handoffs: BTreeMap<String, BTreeSet<(&str, &str)>> = BTreeMap::new();
    let mut cross_area_inbound: BTreeMap<String, BTreeMap<&str, BTreeSet<&str>>> = BTreeMap::new();
    let mut inbound_callers: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut unresolved = 0usize;
    for edge in edges {
        if !is_area_coupling_edge(edge) {
            continue;
        }
        if crate::code_graph::confidence_label(edge.confidence.0) != "extracted" {
            continue;
        }
        if edge.source_file == edge.target_file {
            continue;
        }
        // Contract-node edges are projected as two-hop paths below rather than
        // directly, so synthetic `contract:` prefixes never appear as areas or
        // unresolved endpoints.
        if is_contract_node(&edge.source_file) || is_contract_node(&edge.target_file) {
            continue;
        }
        let source_file = endpoint_file(&edge.source_file, file_paths, &member_file);
        let target_file = endpoint_file(&edge.target_file, file_paths, &member_file);
        if source_file.is_some_and(devmap_extract::languages::is_test_path)
            || target_file.is_some_and(devmap_extract::languages::is_test_path)
            || devmap_extract::languages::is_test_path(&edge.source_file)
            || devmap_extract::languages::is_test_path(&edge.target_file)
        {
            continue;
        }
        if let (Some(source), Some(target)) = (source_file, target_file) {
            if source != target {
                inbound_callers.entry(target).or_default().insert(source);
            }
        }
        let (Some(from), Some(to)) = (
            endpoint_area(
                &edge.source_file,
                lookup_areas,
                file_paths,
                &member_file,
                packages,
                &mut area_of,
            ),
            endpoint_area(
                &edge.target_file,
                lookup_areas,
                file_paths,
                &member_file,
                packages,
                &mut area_of,
            ),
        ) else {
            // An endpoint naming nothing this generation indexed. Counted, not
            // dropped in silence: a relation missing an edge and a relation
            // that found none are different answers.
            unresolved += 1;
            continue;
        };
        if from == to {
            continue;
        }
        // The handoff is recorded only on the area the edge *leaves*, and names
        // the concrete files on both ends. A synthetic Go package node is
        // replaced by the member file the area was resolved through, for the
        // same reason it is replaced in the neighbour list: `package:<dir>/<pkg>`
        // is a vocabulary no consumer can match, and both Python readers of
        // this field assert that each half is an indexed path.
        if let (Some(source), Some(target)) = (source_file, target_file) {
            *handoffs
                .entry(from.clone())
                .or_default()
                .entry((source, target))
                .or_default() += 1;
            handoff_targets
                .entry(from.clone())
                .or_default()
                .insert((source, target), to.clone());
            if edge.edge_kind == EdgeKind::Calls {
                external_call_areas
                    .entry(source)
                    .or_default()
                    .insert(to.clone());
            }
            if source != target {
                cross_area_inbound
                    .entry(to.clone())
                    .or_default()
                    .entry(target)
                    .or_default()
                    .insert(source);
            }
        }
        *depends_on
            .entry(from.clone())
            .or_default()
            .entry(to.clone())
            .or_default() += 1;
        *depended_by
            .entry(to.clone())
            .or_default()
            .entry(from.clone())
            .or_default() += 1;
        *adjacency
            .entry(from.clone())
            .or_default()
            .entry(to.clone())
            .or_default() += 1;
        *adjacency.entry(to).or_default().entry(from).or_default() += 1;
    }

    // Two-hop projection through synthetic contract nodes: every pair of
    // distinct areas whose concrete files bind to the same contract node
    // becomes symmetric neighbors with concrete member-file handoffs.
    for members in contract_members.values() {
        let mut by_area: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for &file in members {
            let area = resolved_area(file, lookup_areas);
            by_area.entry(area).or_default().push(file);
        }
        let area_entries: Vec<(String, Vec<&str>)> = by_area.into_iter().collect();
        for i in 0..area_entries.len() {
            let (ref area_a, ref files_a) = area_entries[i];
            let rep_a = files_a[0];
            for (area_b, files_b) in area_entries.iter().skip(i + 1) {
                let rep_b = files_b[0];
                *handoffs
                    .entry(area_a.clone())
                    .or_default()
                    .entry((rep_a, rep_b))
                    .or_default() += 1;
                handoff_targets
                    .entry(area_a.clone())
                    .or_default()
                    .insert((rep_a, rep_b), area_b.clone());
                contract_handoffs
                    .entry(area_a.clone())
                    .or_default()
                    .insert((rep_a, rep_b));
                *handoffs
                    .entry(area_b.clone())
                    .or_default()
                    .entry((rep_b, rep_a))
                    .or_default() += 1;
                handoff_targets
                    .entry(area_b.clone())
                    .or_default()
                    .insert((rep_b, rep_a), area_a.clone());
                contract_handoffs
                    .entry(area_b.clone())
                    .or_default()
                    .insert((rep_b, rep_a));
                *adjacency
                    .entry(area_a.clone())
                    .or_default()
                    .entry(area_b.clone())
                    .or_default() += 1;
                *adjacency
                    .entry(area_b.clone())
                    .or_default()
                    .entry(area_a.clone())
                    .or_default() += 1;
            }
        }
    }

    AreaCoupling {
        adjacency,
        depends_on,
        depended_by,
        handoffs,
        handoff_targets,
        external_call_areas,
        contract_handoffs,
        cross_area_inbound,
        inbound_callers,
        unresolved_endpoints: unresolved,
    }
}

/// The concrete file one edge endpoint stands for, or `None` when it stands for
/// nothing this generation indexed.
///
/// The file half of [`endpoint_area`]: that function answers which area an
/// endpoint belongs to, this one answers which file the consumer can open. They
/// resolve a synthetic package node the same way — through the `MemberOf` edge
/// — so an endpoint can never contribute an area without also contributing the
/// path that justifies it.
fn endpoint_file<'edges>(
    endpoint: &'edges str,
    file_paths: &BTreeSet<&str>,
    member_file: &BTreeMap<&'edges str, &'edges str>,
) -> Option<&'edges str> {
    if file_paths.contains(endpoint) {
        return Some(endpoint);
    }
    member_file.get(endpoint).copied()
}

/// The area one edge endpoint belongs to, or `None` when it belongs to nothing
/// this generation indexed.
fn endpoint_area(
    endpoint: &str,
    lookup_areas: &[String],
    file_paths: &BTreeSet<&str>,
    member_file: &BTreeMap<&str, &str>,
    packages: Option<&devmap_extract::PackageManifestSet>,
    memo: &mut BTreeMap<String, Option<String>>,
) -> Option<String> {
    if let Some(known) = memo.get(endpoint) {
        return known.clone();
    }
    let answer = if file_paths.contains(endpoint) {
        Some(resolved_area_with_packages(
            endpoint,
            lookup_areas,
            packages,
        ))
    } else {
        member_file
            .get(endpoint)
            .map(|file| resolved_area_with_packages(file, lookup_areas, packages))
    };
    memo.insert(endpoint.to_string(), answer.clone());
    answer
}

fn file_owner_area(
    path: &str,
    packages: Option<&devmap_extract::PackageManifestSet>,
    community_roots: &[String],
) -> String {
    if let Some(pkg) = packages.and_then(|pkgs| pkgs.owner_of(path)) {
        if !pkg.root_dir.is_empty() {
            return pkg.root_dir.clone();
        }
    }
    for root in community_roots {
        if path == root
            || (path.len() > root.len()
                && path.as_bytes()[root.len()] == b'/'
                && path.starts_with(root.as_str()))
        {
            return root.clone();
        }
    }
    file_area(path)
}

fn resolved_area_with_packages(
    path: &str,
    lookup_areas: &[String],
    packages: Option<&devmap_extract::PackageManifestSet>,
) -> String {
    if let Some(pkg) = packages.and_then(|pkgs| pkgs.owner_of(path)) {
        if !pkg.root_dir.is_empty() {
            return pkg.root_dir.clone();
        }
    }
    resolved_area(path, lookup_areas)
}

/// `subsystem_map.area_for_path`, in this kernel: the longest declared
/// subsystem area that prefixes the path, and the file's own parent directory
/// when none does. `lookup_areas` must already be longest-first.
fn resolved_area(path: &str, lookup_areas: &[String]) -> String {
    for area in lookup_areas {
        if path == area
            || (path.len() > area.len()
                && path.as_bytes()[area.len()] == b'/'
                && path.starts_with(area.as_str()))
        {
            return area.clone();
        }
    }
    file_area(path)
}

fn build_dependents(
    edges: &[ResolvedEdge],
) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, usize>) {
    let mut importers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in edges {
        if !matches!(edge.edge_kind, EdgeKind::Imports | EdgeKind::WiredTo) {
            continue;
        }
        if edge.source_file == edge.target_file {
            continue;
        }
        importers
            .entry(edge.target_file.clone())
            .or_default()
            .insert(edge.source_file.clone());
    }
    let mut dependents = BTreeMap::new();
    let mut totals = BTreeMap::new();
    for (target, sources) in importers {
        let total = sources.len();
        let listed: Vec<String> = sources.into_iter().take(DEPENDENTS_CAP).collect();
        if total > listed.len() {
            totals.insert(target.clone(), total);
        }
        dependents.insert(target, listed);
    }
    (dependents, totals)
}

/// Join a relative default output to the indexed repo root. Absolute paths
/// are left unchanged so `--output /tmp/map.json` still works.
pub fn resolve_manifest_output(repo_root: Option<&str>, output: &Path) -> PathBuf {
    if output.is_absolute() {
        return output.to_path_buf();
    }
    match repo_root {
        Some(root) if !root.is_empty() => Path::new(root).join(output),
        _ => output.to_path_buf(),
    }
}

/// Refuse to clobber a Python (or otherwise foreign) `repo_map.json` unless
/// `force` is set. Identity is `map_engine == "devmap-rust"` — missing that
/// key is the live Python schema.
pub fn write_manifest_atomically(path: &Path, json: &str, force: bool) -> anyhow::Result<bool> {
    write_consumer_artifact(path, json.as_bytes(), force, "/map_engine", "repo map")
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::artifacts::is_foreign_artifact;
    use crate::artifacts::test_support::{empty_analysis, freshness, tmp_artifact_file};
    use devmap_extract::extract_file;

    fn tmp_map(contents: &str) -> std::path::PathBuf {
        tmp_artifact_file("devmap-manifest", "repo_map.json", contents)
    }

    /// The manifest's important-file list matches on equality, not inequality.
    ///
    /// `==` flipped to `!=` survived: nothing asserted *which* files land in
    /// `important_files`, so a list containing every file except the important
    /// ones read as correct. This is the first thing an agent reads to orient
    /// in a repository.
    #[test]
    fn important_files_are_the_named_ones_and_nothing_else() {
        let extractions = vec![
            extract_file("README.md", "# hi\n"),
            extract_file("Cargo.toml", "[package]\n"),
            extract_file("src/random.py", "def x(): pass\n"),
            extract_file("docs/PLAN.md", "# plan\n"),
        ];
        let manifest = lean_manifest(&extractions, &empty_analysis(), freshness());

        assert!(
            manifest.important_files.contains(&"README.md".to_string()),
            "README.md must be important: {:?}",
            manifest.important_files
        );
        assert!(manifest.important_files.contains(&"Cargo.toml".to_string()));
        assert!(
            manifest
                .important_files
                .contains(&"docs/PLAN.md".to_string()),
            "a PLAN.md suffix match must be important"
        );
        assert!(
            !manifest
                .important_files
                .contains(&"src/random.py".to_string()),
            "an ordinary source file must NOT be important: {:?}",
            manifest.important_files
        );
    }

    /// The JSON budget is a multiple of the token budget, and the JSON is real.
    ///
    /// `*` flipped to `+` survived because nothing exercised the shrink loop,
    /// and the whole body of `generate_lean_manifest_json` could be replaced
    /// with `String::new()` because nothing asserted it returned parseable
    /// JSON carrying the manifest's content.
    #[test]
    fn lean_manifest_json_is_real_parseable_output_within_budget() {
        // `PLAN.md` matches by suffix, so these land in `important_files`
        // (capped at 15). The paths are deliberately long: the lean manifest is
        // small by construction, and unless it exceeds MANIFEST+4 bytes the
        // fixture cannot tell `MANIFEST * 4` from `MANIFEST + 4`.
        let deep = "nested_directory_segment".repeat(8);
        let extractions: Vec<_> = (0..30)
            .map(|i| extract_file(&format!("src/{deep}/mod{i:04}/PLAN.md"), "# doc\n"))
            .collect();

        let json = generate_lean_manifest_json(&extractions, &empty_analysis(), freshness());
        assert!(!json.is_empty(), "the manifest JSON must not be empty");

        let value: Value = serde_json::from_str(&json).expect("manifest JSON must parse");
        assert_eq!(
            value.get("freshness").and_then(|f| f.get("head_sha")),
            Some(&Value::String("abc123".to_string())),
            "the manifest must carry the real freshness identity"
        );
        assert!(
            value.get("important_files").is_some(),
            "the manifest must carry its important_files key: {json}"
        );

        // The shrink loop bounds output at MANIFEST tokens x 4 bytes. With `+`
        // instead of `*` the bound collapses to roughly the token count, and a
        // manifest this size can no longer fit.
        let max = Budget::MANIFEST as usize * 4;
        assert!(
            json.len() <= max,
            "manifest JSON is {} bytes, over the {max}-byte budget",
            json.len()
        );
        assert!(
            json.len() > Budget::MANIFEST as usize + 4,
            "this manifest is {} bytes; it must exceed MANIFEST+4 or the test \
             cannot distinguish `MANIFEST * 4` from `MANIFEST + 4`",
            json.len()
        );
    }

    /// Language collection rejects empty and `unknown`, and needs both guards.
    ///
    /// `&&` flipped to `||` survived: with `||`, an empty language passes the
    /// `!= "unknown"` half and is admitted, so the manifest advertises a
    /// language that does not exist.
    #[test]
    fn manifest_languages_exclude_empty_and_unknown() {
        let mut blank = extract_file("a.txt", "x\n");
        blank.language = String::new();
        let mut unknown = extract_file("b.bin", "x\n");
        unknown.language = "unknown".to_string();
        let real = extract_file("c.py", "def x(): pass\n");

        let json = {
            let extractions = [blank, unknown, real];
            let analysis = empty_analysis();
            let fresh = freshness();
            let lean = lean_manifest(&extractions, &analysis, fresh.clone());
            consumer_manifest_json(
                &extractions,
                &analysis,
                &fresh,
                &lean,
                &[],
                &crate::inventory::RepoInventory::unavailable("fixture: no tree"),
                None,
                None,
            )
        };
        let value: Value = serde_json::from_str(&json).expect("consumer manifest parses");
        let languages: Vec<&str> = value["languages"]
            .as_array()
            .expect("languages array")
            .iter()
            .filter_map(Value::as_str)
            .collect();

        assert!(
            languages.contains(&"python"),
            "real languages are kept: {languages:?}"
        );
        assert!(
            !languages.contains(&""),
            "an empty language must never be advertised: {languages:?}"
        );
        assert!(
            !languages.contains(&"unknown"),
            "`unknown` must never be advertised: {languages:?}"
        );
    }

    /// Build the consumer manifest the way `generate_manifest_with_edges` does.
    fn consumer_json(
        extractions: &[Extraction],
        analysis: &AnalysisSummary,
        edges: &[ResolvedEdge],
    ) -> Value {
        let fresh = freshness();
        let lean = lean_manifest(extractions, analysis, fresh.clone());
        let json = consumer_manifest_json(
            extractions,
            analysis,
            &fresh,
            &lean,
            edges,
            &crate::inventory::RepoInventory::unavailable("fixture: no tree"),
            None,
            None,
        );
        serde_json::from_str(&json).expect("consumer manifest parses")
    }

    fn script_entry(path: &str) -> Extraction {
        let mut ext = extract_file(path, "def main(): pass\n");
        ext.wiring.push(devmap_extract::model::WiringAnnotation {
            kind: WiringKind::ScriptEntry,
            target_symbol: path.to_string(),
            details: "entry".to_string(),
        });
        ext
    }

    /// `repo_map.json` must not claim a healthy graph when the analysis degraded.
    ///
    /// `graph_degraded` was a literal `false` on every path while the same
    /// `AnalysisSummary` could say `Partial`, and `code_graph.json` — written in
    /// the same build from the same value — rendered it honestly. The consumer
    /// that matters is `RepoMapper.map_is_stale`
    /// (`src/devcouncil/indexing/repo_mapper.py`), whose fail-closed branch
    /// `if bool(repo_map.get("graph_degraded")): return True` could never fire,
    /// so `--if-stale`, `watch` and `verify` accepted a map built from a
    /// partition that never settled.
    #[test]
    fn a_degraded_analysis_is_not_reported_as_a_healthy_graph() {
        let extractions = vec![script_entry("main.py")];
        let mut analysis = empty_analysis();
        analysis.status = AnalysisStatus::Partial {
            reason: "louvain hit MAX_PASSES without converging".to_string(),
        };

        let value = consumer_json(&extractions, &analysis, &[]);

        assert_eq!(
            value["graph_degraded"], true,
            "a Partial analysis must degrade the map: {value}"
        );
        let reason = value["graph_degraded_reason"].as_str().unwrap_or("");
        assert!(
            reason.contains("louvain"),
            "the reason must name the cause, got {reason:?}"
        );

        // The healthy case must stay healthy, or the fail-closed branch becomes
        // an unconditional rebuild.
        let healthy = consumer_json(&extractions, &empty_analysis(), &[]);
        assert_eq!(healthy["graph_degraded"], false);
        assert_eq!(healthy["graph_degraded_reason"], "");
    }

    /// The two artifacts of one build must not contradict each other about
    /// liveness.
    ///
    /// `unwired_candidates` was a literal `[]` in `repo_map.json` while
    /// `code_graph.json` computed it from the same `extractions` and `edges`
    /// that `consumer_manifest_json` already receives. `unreachable_files` is
    /// never computed by this kernel at all, yet `repo_map.json` gated its
    /// unreliability flag on `entry_roots.is_empty()` — false on any repository
    /// with an entry root — while `code_graph.json` sets the same flag
    /// unconditionally.
    #[test]
    fn the_manifest_reports_liveness_it_computed_and_flags_what_it_did_not() {
        let orphan = extract_file("orphan.py", "def g(): pass\n");
        let used = extract_file("used.py", "def h(): pass\n");
        let app = extract_file("app.py", "import used\n");
        let extractions = vec![script_entry("main.py"), orphan, used, app];
        let edges = vec![import_edge("app.py", "used.py")];

        let value = consumer_json(&extractions, &empty_analysis(), &edges);

        let unwired: Vec<&str> = value["unwired_candidates"]
            .as_array()
            .expect("unwired_candidates array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            unwired.contains(&"orphan.py"),
            "an unimported non-entry file is an unwired candidate: {unwired:?}"
        );
        assert!(
            !unwired.contains(&"main.py"),
            "an entry root is never unwired: {unwired:?}"
        );

        // Retired from "the flag is unconditional" (W1.1/W2.4). Reachability is
        // computed by the component pass now, so an `Ok` analysis answers it
        // and neither the flag nor the marker is set. The axis is preserved:
        // the two artifacts must agree, and a populated list must never sit
        // beside a "never computed" note.
        assert_eq!(
            value["liveness_unreachable_unreliable"], false,
            "this fixture's analysis is `Ok`, so the answer stands — and it must \
             match what `code_graph.json` says for the same input"
        );
        assert!(
            value["liveness_meta"]["unavailable"]
                .get("unreachable_files")
                .is_none(),
            "a computed answer must not also be declared unavailable: {:?}",
            value["liveness_meta"]["unavailable"]
        );
    }

    /// The two artifacts must agree about a refused component scan, and neither
    /// may publish its empty `clusters` as a result.
    ///
    /// The manifest already sets `liveness_unreachable_unreliable` on a refusal
    /// and then published `dead_clusters: []` two lines later — the same fact
    /// stated twice with opposite meanings, and the reassuring statement is the
    /// one a reader acts on. Both keys now come from `DeadClusterScan`'s own
    /// accessors, so this asserts the surface, not a second copy of the rule.
    #[test]
    fn a_refused_component_scan_is_absent_from_the_manifest_not_empty_in_it() {
        let extractions = vec![extract_file("k.py", "def a(): pass\n")];

        let computed = consumer_json(&extractions, &empty_analysis(), &[]);
        assert_eq!(
            computed["dead_clusters"],
            json!([]),
            "a scan that ran and found none is a finding, and stays a list"
        );
        assert_eq!(computed["dead_clusters_incomplete"], json!(null));

        let mut refused = empty_analysis();
        refused.dead_clusters.refused_oversized_graph = true;
        refused.dead_clusters.clusters.clear();
        let value = consumer_json(&extractions, &refused, &[]);
        assert_eq!(
            value["liveness_unreachable_unreliable"], true,
            "precondition: the refusal reaches the flag it always reached"
        );
        assert_eq!(
            value["dead_clusters"],
            json!(null),
            "and it must reach the list too; `[]` beside that flag says the \
             component pass ran and found nothing"
        );
        assert!(
            value["dead_clusters_incomplete"]
                .as_str()
                .is_some_and(|reason| reason
                    .contains(&devmap_analyze::dead_clusters::DEAD_CLUSTER_MAX_NODES.to_string())),
            "with the ceiling named, so a reader knows a rebuild will not help: {:?}",
            value["dead_clusters_incomplete"]
        );
    }

    /// A truncated list must not report its truncated length as the total.
    ///
    /// `entry_roots` is capped at 20 for the token budget, and
    /// `liveness_meta.entry_roots.count` was `lean.entry_roots.len()` — the
    /// post-truncation length. `code_graph.json` emits the same list uncapped,
    /// so a 25-root repository had one artifact saying 25 and the other 20.
    #[test]
    fn entry_root_count_is_the_true_total_not_the_truncated_length() {
        let extractions: Vec<Extraction> = (0..25)
            .map(|i| script_entry(&format!("svc{i:02}/main.py")))
            .collect();

        let value = consumer_json(&extractions, &empty_analysis(), &[]);

        assert_eq!(
            value["entry_roots"].as_array().map(Vec::len),
            Some(20),
            "the list itself stays capped"
        );
        let meta = &value["liveness_meta"]["entry_roots"];
        assert_eq!(
            meta["total"], 25,
            "the count must be the real total, not the cap: {meta}"
        );
        assert_eq!(meta["shown"], 20);
        assert_eq!(meta["truncated"], true);
    }

    fn import_edge(source: &str, target: &str) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source.to_string(),
            target_file: target.to_string(),
            source_symbol: format!("{source}::s"),
            target_symbol: format!("{target}::t"),
            edge_kind: EdgeKind::Imports,
            confidence: Confidence::DETERMINISTIC,
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    /// `build_dependents` counts real importers, and only real ones.
    ///
    /// Mutation testing replaced this function wholesale and flipped every
    /// comparison in it without a failure — nothing asserted its output at all.
    /// It feeds the manifest's dependency counts, so a silent miscount there is
    /// a wrong answer a consumer cannot detect.
    #[test]
    fn dependents_counts_distinct_cross_file_importers() {
        let edges = vec![
            import_edge("a.py", "lib.py"),
            import_edge("b.py", "lib.py"),
            // Duplicate importer: a set, so it must count once.
            import_edge("a.py", "lib.py"),
            // Self-import must be skipped, or every file depends on itself.
            import_edge("lib.py", "lib.py"),
            // A non-Imports edge must not contribute.
            ResolvedEdge {
                edge_kind: EdgeKind::Calls,
                ..import_edge("c.py", "lib.py")
            },
        ];

        let (dependents, totals) = build_dependents(&edges);

        assert_eq!(
            dependents.get("lib.py").map(Vec::as_slice),
            Some(["a.py".to_string(), "b.py".to_string()].as_slice()),
            "only distinct cross-file importers over Imports edges count"
        );
        assert!(
            !dependents.contains_key("c.py") && !dependents.contains_key("a.py"),
            "a Calls edge must not create a dependency entry"
        );
        // Under the cap, so nothing is reported as truncated. The `total >
        // listed.len()` guard must be strict: reporting a total here would tell
        // a consumer the list was capped when it was complete.
        assert!(
            totals.is_empty(),
            "an uncapped list must not report a separate total: {totals:?}"
        );
    }

    #[test]
    fn dependents_reports_a_total_only_when_the_list_is_capped() {
        let edges: Vec<ResolvedEdge> = (0..DEPENDENTS_CAP + 5)
            .map(|i| import_edge(&format!("src{i:05}.py"), "lib.py"))
            .collect();

        let (dependents, totals) = build_dependents(&edges);

        assert_eq!(
            dependents["lib.py"].len(),
            DEPENDENTS_CAP,
            "the listed importers must be capped"
        );
        assert_eq!(
            totals.get("lib.py"),
            Some(&(DEPENDENTS_CAP + 5)),
            "a capped list must carry the true total — never present a capped \
             sample as complete coverage"
        );
    }

    /// A relative manifest path is resolved against a non-empty repo root only.
    ///
    /// The `!root.is_empty()` guard was replaceable with `true`: an empty root
    /// would then join to a bare relative path, silently writing the manifest
    /// somewhere other than intended.
    #[test]
    fn manifest_output_resolves_against_a_usable_repo_root() {
        let rel = Path::new("out/repo_map.json");
        assert_eq!(
            resolve_manifest_output(Some("/repo"), rel),
            Path::new("/repo/out/repo_map.json")
        );
        // An empty root is not a root.
        assert_eq!(resolve_manifest_output(Some(""), rel), rel.to_path_buf());
        assert_eq!(resolve_manifest_output(None, rel), rel.to_path_buf());
        // An absolute output ignores the root entirely.
        let abs = Path::new("/tmp/x/repo_map.json");
        assert_eq!(
            resolve_manifest_output(Some("/repo"), abs),
            abs.to_path_buf()
        );
    }

    /// The guard that stops devmap overwriting someone else's repo map.
    ///
    /// Mutation testing replaced this whole function with `Ok(true)` and no
    /// test noticed — meaning nothing pinned the *negative* case, which is the
    /// one that matters for usability: if it always answers "foreign", devmap
    /// can never refresh a map it wrote itself. The positive case matters for
    /// safety: the live `.devcouncil/repo_map.json` in a DevCouncil repo is
    /// generated by the frozen Python mapper and must never be clobbered.
    #[test]
    fn foreign_repo_map_detection_distinguishes_both_directions() {
        // Our own map: not foreign, so a refresh is allowed.
        let ours = tmp_map(&format!(r#"{{"map_engine": "{CONSUMER_MAP_ENGINE}"}}"#));
        assert!(
            !is_foreign_artifact(&ours, "/map_engine").unwrap(),
            "a map devmap wrote itself must be refreshable, or devmap can never \
             update its own output"
        );

        // Someone else's map: foreign, so it is protected.
        let theirs = tmp_map(r#"{"map_engine": "python-repo-mapper"}"#);
        assert!(
            is_foreign_artifact(&theirs, "/map_engine").unwrap(),
            "another engine's map must be protected from being overwritten"
        );

        // No engine marker at all — treat as foreign. Absence of proof that we
        // wrote it is not proof that we did.
        let unmarked = tmp_map(r#"{"files": []}"#);
        assert!(
            is_foreign_artifact(&unmarked, "/map_engine").unwrap(),
            "a map with no engine marker must be treated as foreign"
        );

        // Unparseable content is foreign too: a check that could not run must
        // not report the same result as a check that ran and passed.
        let broken = tmp_map("not json at all {{{");
        assert!(
            is_foreign_artifact(&broken, "/map_engine").unwrap(),
            "unreadable content must fail closed, not be assumed ours"
        );

        for path in [ours, theirs, unmarked, broken] {
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn area_adjacency_excludes_test_endpoints_and_test_only_packages() {
        let lookup_areas = vec![
            "pkg/alpha".to_string(),
            "pkg/beta".to_string(),
            "pkg/gamma".to_string(),
        ];
        let file_paths: BTreeSet<&str> = [
            "pkg/alpha/a.go",
            "pkg/alpha/a_test.go",
            "pkg/beta/a_test.go",
            "pkg/beta/z.go",
            "pkg/gamma/g_tests.rs",
            "tests/e2e.go",
        ]
        .into_iter()
        .collect();
        let make_edge = |src: &str, tgt: &str, kind: EdgeKind| ResolvedEdge {
            source_file: src.to_string(),
            target_file: tgt.to_string(),
            source_symbol: src.to_string(),
            target_symbol: tgt.to_string(),
            edge_kind: kind,
            confidence: devmap_extract::model::Confidence::DETERMINISTIC,
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        };
        let edges = vec![
            // Mixed Go package where the test file appears before the production file.
            make_edge(
                "pkg/beta/a_test.go",
                "package:pkg/beta/beta",
                EdgeKind::MemberOf,
            ),
            make_edge("pkg/beta/z.go", "package:pkg/beta/beta", EdgeKind::MemberOf),
            // Test-only package.
            make_edge(
                "pkg/gamma/g_tests.rs",
                "package:pkg/gamma/gamma_test",
                EdgeKind::MemberOf,
            ),
            // Production-to-production via synthetic package: must be kept with production member.
            make_edge("pkg/alpha/a.go", "package:pkg/beta/beta", EdgeKind::Imports),
            // Production-to-test-only package: must be dropped.
            make_edge(
                "pkg/alpha/a.go",
                "package:pkg/gamma/gamma_test",
                EdgeKind::Imports,
            ),
            // Test-to-production edges: must be dropped.
            make_edge(
                "pkg/alpha/a_test.go",
                "pkg/gamma/g_tests.rs",
                EdgeKind::Calls,
            ),
            make_edge("tests/e2e.go", "pkg/alpha/a.go", EdgeKind::Calls),
        ];

        let coupling = area_adjacency(&lookup_areas, &file_paths, &edges, None);
        assert_eq!(coupling.unresolved_endpoints, 0);
        assert_eq!(
            coupling
                .adjacency
                .get("pkg/alpha")
                .map(|m| m.keys().cloned().collect::<Vec<_>>()),
            Some(vec!["pkg/beta".to_string()])
        );
        assert!(
            !coupling.adjacency.contains_key("pkg/gamma"),
            "test-only area must not appear in adjacency: {:?}",
            coupling.adjacency
        );
        assert_eq!(
            coupling
                .handoffs
                .get("pkg/alpha")
                .map(|m| m.keys().copied().collect::<Vec<_>>()),
            Some(vec![("pkg/alpha/a.go", "pkg/beta/z.go")])
        );
    }

    #[test]
    fn wired_to_seam_edges_couple_subsystems_neighbors_handoffs_and_dependents() {
        assert!(is_area_coupling(EdgeKind::WiredTo));

        let edges = vec![devmap_resolve::model::ResolvedEdge::resolved(
            "backend/dc/devmap/devmap.go".into(),
            "rust/devmap-cli/src/main.rs".into(),
            "backend/dc/devmap/devmap.go::Invoke".into(),
            "rust/devmap-cli/src/main.rs".into(),
            EdgeKind::WiredTo,
            std::sync::Arc::new(devmap_resolve::model::Resolution::UniqueNamespaced {
                target_symbol: "rust/devmap-cli/src/main.rs".into(),
                target_file: "rust/devmap-cli/src/main.rs".into(),
            }),
            Some("process_invocation:devmap".into()),
        )];

        let (deps, _) = build_dependents(&edges);
        assert_eq!(
            deps.get("rust/devmap-cli/src/main.rs"),
            Some(&vec!["backend/dc/devmap/devmap.go".to_string()]),
            "build_dependents must include EdgeKind::WiredTo callers"
        );

        let lookup_areas = vec![
            "backend/dc/devmap".to_string(),
            "rust/devmap-cli/src".to_string(),
        ];
        let file_paths: BTreeSet<&str> =
            ["backend/dc/devmap/devmap.go", "rust/devmap-cli/src/main.rs"]
                .into_iter()
                .collect();
        let coupling = area_adjacency(&lookup_areas, &file_paths, &edges, None);
        assert_eq!(
            coupling
                .adjacency
                .get("backend/dc/devmap")
                .and_then(|m| m.get("rust/devmap-cli/src"))
                .copied(),
            Some(1),
            "WiredTo seam edge must couple Go and Rust areas symmetrically: {:?}",
            coupling.adjacency
        );
        assert_eq!(
            coupling
                .adjacency
                .get("rust/devmap-cli/src")
                .and_then(|m| m.get("backend/dc/devmap"))
                .copied(),
            Some(1),
            "WiredTo seam edge must couple Rust and Go areas symmetrically: {:?}",
            coupling.adjacency
        );
        assert_eq!(
            coupling
                .handoffs
                .get("backend/dc/devmap")
                .and_then(|m| m.get(&("backend/dc/devmap/devmap.go", "rust/devmap-cli/src/main.rs")))
                .copied(),
            Some(1),
            "WiredTo seam edge must record directed file handoff: {:?}",
            coupling.handoffs
        );
    }

    fn community(id: u32, members: &[&str]) -> CommunityReport {
        CommunityReport {
            community_id: id,
            name: format!("community-{id}"),
            members: members.iter().map(|s| (*s).to_string()).collect(),
            cohesion_score: 0.5,
            ..Default::default()
        }
    }

    #[test]
    fn dominant_directory_selection_prefers_prod_count_then_shorter_path_then_lexicographical() {
        // Community with a test file sorting alphabetically first, plus 1 file in
        // `aaa/small` and 2 production files in `zzz/core`: must select `zzz/core`
        // and production `critical_files`/`entry_points` inside `zzz/core`.
        let mixed = community(
            1,
            &[
                "aaa/a_test.py",
                "aaa/small/one.py",
                "zzz/core/alpha.py",
                "zzz/core/beta.py",
                "zzz/core/gamma.py",
                "zzz/core/test_alpha.py",
            ],
        );
        let sel = select_community_representative(&mixed).expect("selection");
        assert_eq!(sel.area, "zzz/core");
        assert_eq!(sel.representative_path, "zzz/core/alpha.py");
        assert_eq!(
            sel.entry_points,
            vec![
                "zzz/core/alpha.py".to_string(),
                "zzz/core/beta.py".to_string()
            ]
        );
        assert_eq!(sel.prod_member_count, 4);
        assert_eq!(sel.total_member_count, 6);

        // Tie on production count: shorter directory path wins even if lexicographically later.
        let tie_len = community(
            2,
            &[
                "aaa/very/long/dir/a.py",
                "aaa/very/long/dir/b.py",
                "pkg/x.py",
                "pkg/y.py",
            ],
        );
        let sel_len = select_community_representative(&tie_len).expect("selection");
        assert_eq!(sel_len.area, "pkg");
        assert_eq!(sel_len.representative_path, "pkg/x.py");

        // Tie on both count and path length: lexicographically earlier area wins.
        let tie_lex = community(3, &["pkg_b/a.py", "pkg_b/b.py", "pkg_a/c.py", "pkg_a/d.py"]);
        let sel_lex = select_community_representative(&tie_lex).expect("selection");
        assert_eq!(sel_lex.area, "pkg_a");
        assert_eq!(sel_lex.representative_path, "pkg_a/c.py");
    }

    #[test]
    fn test_only_communities_are_demoted_below_production_communities() {
        let extractions = vec![
            extract_file("tests/t1.py", "def test_1(): pass\n"),
            extract_file("tests/t2.py", "def test_2(): pass\n"),
            extract_file("tests/t3.py", "def test_3(): pass\n"),
            extract_file("tests/t4.py", "def test_4(): pass\n"),
            extract_file("core/app.py", "def run(): pass\n"),
            extract_file("core/test_app.py", "def test_run(): pass\n"),
        ];
        let mut analysis = empty_analysis();
        analysis.communities = vec![
            // Larger total member count, but 0 production files.
            community(
                1,
                &["tests/t1.py", "tests/t2.py", "tests/t3.py", "tests/t4.py"],
            ),
            // Smaller total member count, but 1 production file.
            community(2, &["core/app.py", "core/test_app.py"]),
        ];

        let value = consumer_json(&extractions, &analysis, &[]);
        let subs = value["subsystems"].as_array().expect("subsystems");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0]["area"], "core");
        assert_eq!(subs[0]["critical_files"], json!(["core/app.py"]));
        assert_eq!(subs[0]["entry_points"], json!([]));

        let aux = value["auxiliary_areas"]
            .as_array()
            .expect("auxiliary_areas");
        assert_eq!(aux.len(), 1);
        assert_eq!(aux[0]["area"], "tests");
        assert_eq!(aux[0]["category"], "test");
        assert_eq!(
            aux[0]["critical_files"],
            json!(["tests/t1.py", "tests/t2.py", "tests/t3.py", "tests/t4.py"])
        );
        assert_eq!(aux[0]["entry_points"], json!([]));
    }

    #[test]
    fn consumer_manifest_backfills_duplicates_and_root_areas_beyond_lean_cap() {
        let unique_count = CONSUMER_SUBSYSTEM_CAP + 5;
        let mut extractions = Vec::new();
        let mut communities = Vec::new();

        // Root-only community with high member count: must be dropped and backfilled.
        for name in ["root_a.py", "root_b.py", "root_c.py", "root_d.py"] {
            extractions.push(extract_file(name, "def r(): pass\n"));
        }
        communities.push(community(
            0,
            &["root_a.py", "root_b.py", "root_c.py", "root_d.py"],
        ));

        // Duplicate-area community targeting `pkg000` with high member count:
        // second community for `pkg000` must be backfilled without losing a slot.
        for name in ["pkg000/dup_a.py", "pkg000/dup_b.py", "pkg000/dup_c.py"] {
            extractions.push(extract_file(name, "def d(): pass\n"));
        }
        communities.push(community(
            1,
            &["pkg000/dup_a.py", "pkg000/dup_b.py", "pkg000/dup_c.py"],
        ));

        for i in 0..unique_count {
            let a = format!("pkg{i:03}/a.py");
            let b = format!("pkg{i:03}/b.py");
            extractions.push(extract_file(&a, "def a(): pass\n"));
            extractions.push(extract_file(&b, "def b(): pass\n"));
            communities.push(CommunityReport {
                community_id: (i + 2) as u32,
                name: format!("community-{}", i + 2),
                members: vec![a, b],
                cohesion_score: 0.5,
                ..Default::default()
            });
        }

        let mut analysis = empty_analysis();
        analysis.communities = communities;

        // Lean manifest remains capped at SUBSYSTEM_CAP (20).
        let lean = lean_manifest(&extractions, &analysis, freshness());
        assert_eq!(lean.subsystems.len(), SUBSYSTEM_CAP);

        // Consumer manifest decouples from lean_manifest and backfills to CONSUMER_SUBSYSTEM_CAP.
        let value = consumer_json(&extractions, &analysis, &[]);
        let subs = value["subsystems"].as_array().expect("subsystems");
        assert_eq!(subs.len(), CONSUMER_SUBSYSTEM_CAP);
        assert!(subs.len() > lean.subsystems.len());
        let meta = &value["liveness_meta"]["subsystems"];
        assert_eq!(meta["shown"], CONSUMER_SUBSYSTEM_CAP);
        assert_eq!(meta["dropped_no_area"], 1);
        assert_eq!(meta["truncated"], true);

        // Every emitted area is unique and non-root.
        let areas: BTreeSet<&str> = subs.iter().filter_map(|s| s["area"].as_str()).collect();
        assert_eq!(areas.len(), CONSUMER_SUBSYSTEM_CAP);
        assert!(!areas.contains("."));
    }

    #[test]
    fn consumer_manifest_subsystem_ordering_is_byte_identical_across_input_permutations() {
        let extractions = vec![
            extract_file("alpha/a.py", "def a(): pass\n"),
            extract_file("alpha/b.py", "def b(): pass\n"),
            extract_file("beta/a.py", "def a(): pass\n"),
            extract_file("beta/b.py", "def b(): pass\n"),
            extract_file("gamma/a.py", "def a(): pass\n"),
            extract_file("gamma/test_a.py", "def test_a(): pass\n"),
        ];
        let c1 = community(1, &["alpha/a.py", "alpha/b.py"]);
        let c2 = community(2, &["beta/a.py", "beta/b.py"]);
        let c3 = community(3, &["gamma/a.py", "gamma/test_a.py"]);

        let mut analysis_a = empty_analysis();
        analysis_a.communities = vec![c1.clone(), c2.clone(), c3.clone()];
        let mut analysis_b = empty_analysis();
        analysis_b.communities = vec![c3, c2, c1];

        let fresh = freshness();
        let (_, json_a) =
            generate_manifest_with_edges(&extractions, &analysis_a, fresh.clone(), &[], None);
        let (_, json_b) = generate_manifest_with_edges(&extractions, &analysis_b, fresh, &[], None);
        assert_eq!(
            json_a, json_b,
            "consumer manifest must be byte-identical regardless of community input order"
        );
    }

    fn call_edge(source: &str, target: &str) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source.to_string(),
            target_file: target.to_string(),
            source_symbol: format!("{source}::caller"),
            target_symbol: format!("{target}::callee"),
            edge_kind: EdgeKind::Calls,
            confidence: Confidence::DETERMINISTIC,
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    fn sym(name: &str, kind: SymbolKind, is_exported: bool) -> ExtractedSymbol {
        ExtractedSymbol {
            name: name.to_string(),
            qualified_name: name.to_string(),
            kind,
            span: Span {
                start_byte: 0,
                end_byte: 1,
            },
            is_exported,
            docstring: None,
            signature: None,
            parent_symbol: None,
            body_signature: None,
            declaration_hash: None,
            return_type: None,
            php_namespace: None,
            is_test_scoped: false,
        }
    }

    fn wiring(kind: WiringKind, target: &str, details: &str) -> WiringAnnotation {
        WiringAnnotation {
            kind,
            target_symbol: target.to_string(),
            details: details.to_string(),
        }
    }

    fn role_of_ext(
        ext: &Extraction,
        external_calls: &BTreeMap<&str, BTreeSet<String>>,
    ) -> &'static str {
        let lowered = format!(
            "/{}",
            ext.file_path.replace('\\', "/").trim_start_matches('/')
        )
        .to_ascii_lowercase();
        classify_file_role(&ext.file_path, &lowered, Some(ext), external_calls)
    }

    #[test]
    fn role_classifier_aligns_non_code_file_kinds_with_named_buckets() {
        let no_calls = BTreeMap::new();

        let doc = extract_file("pkg/NOTES.md", "# Notes\n");
        assert_eq!(file_kind(&doc.file_path, extraction_language(&doc)), "doc");
        assert_eq!(role_of_ext(&doc, &no_calls), "docs");

        let cfg = extract_file("pkg/Cargo.toml", "[package]\nname = \"x\"\n");
        assert_eq!(
            file_kind(&cfg.file_path, extraction_language(&cfg)),
            "config"
        );
        assert_eq!(role_of_ext(&cfg, &no_calls), "config");

        let script = extract_file("pkg/build.sh", "#!/bin/sh\necho hi\n");
        assert_eq!(
            file_kind(&script.file_path, extraction_language(&script)),
            "script"
        );
        assert_eq!(role_of_ext(&script, &no_calls), "scripts");

        let db = extract_file("pkg/state.sqlite", "");
        assert_eq!(
            file_kind(&db.file_path, extraction_language(&db)),
            "database"
        );
        assert_eq!(role_of_ext(&db, &no_calls), "database");
    }

    #[test]
    fn role_classifier_respects_ordered_precedence_and_graph_signals() {
        let mut external_calls: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        external_calls.insert(
            "pkg/coordinator.rs",
            ["area_a".to_string(), "area_b".to_string()]
                .into_iter()
                .collect(),
        );

        // 1. Fixture / TestFile wiring beats api path and routes.
        let mut fixture = extract_file("pkg/api/sample.py", "def handle():\n    return 1\n");
        fixture
            .wiring
            .push(wiring(WiringKind::Fixture, "pkg/api/sample.py", "fixture"));
        assert_eq!(role_of_ext(&fixture, &external_calls), "tests");

        // 2. Entry wiring (Launcher / ConfigEntryPoint / non-test RuntimeEntryPoint) beats api.
        let mut launcher = extract_file("pkg/api/boot.py", "def start():\n    pass\n");
        launcher
            .wiring
            .push(wiring(WiringKind::Launcher, "pkg/api/boot.py", "launcher"));
        assert_eq!(role_of_ext(&launcher, &external_calls), "entry");

        // Inline #[test] RuntimeEntryPoint must NOT misclassify a regular module as entry.
        let mut inline_test_mod = extract_file("pkg/engine.rs", "pub fn run() {}\n");
        inline_test_mod.wiring.push(wiring(
            WiringKind::RuntimeEntryPoint,
            "pkg/engine.rs::tests::it_works",
            devmap_extract::wiring::RUST_TEST_HARNESS,
        ));
        assert_eq!(role_of_ext(&inline_test_mod, &external_calls), "core");

        // 3. FrameworkDecorator-only file classifies as api (not entry).
        let mut decorated = extract_file("pkg/users.py", "def list_users():\n    return []\n");
        decorated.wiring.push(wiring(
            WiringKind::FrameworkDecorator,
            "pkg/users.py",
            "route decorator",
        ));
        assert_eq!(role_of_ext(&decorated, &external_calls), "api");

        // 4. UI: MarkupAnchor / StyleRule or static markup / stylesheet.
        let mut ui_mod = extract_file("pkg/widget.ts", "const x = 1;\n");
        ui_mod
            .symbols
            .push(sym("#app", SymbolKind::MarkupAnchor, false));
        assert_eq!(role_of_ext(&ui_mod, &external_calls), "ui");

        let css = extract_file("pkg/theme.css", ".btn { color: red; }\n");
        assert_eq!(role_of_ext(&css, &external_calls), "ui");

        // 5. Models: majority type declarations.
        let types_only = extract_file(
            "pkg/records.rs",
            "pub struct Alpha { pub id: u32 }\npub enum Beta { One, Two }\npub fn helper() {}\n",
        );
        assert_eq!(role_of_ext(&types_only, &external_calls), "models");

        // 6. Services: coordinates calls across 2+ external subsystems.
        let coordinator = extract_file("pkg/coordinator.rs", "pub fn orchestrate() {}\n");
        assert_eq!(role_of_ext(&coordinator, &external_calls), "services");

        // 7. Core: exported function/method/macro without earlier signals.
        let core_mod = extract_file(
            "pkg/compute.rs",
            "pub fn calculate(x: i32) -> i32 { x + 1 }\n",
        );
        assert_eq!(role_of_ext(&core_mod, &external_calls), "core");

        // 8. Other: file without structural signals.
        let mut empty = extract_file("pkg/blob.bin", "");
        empty.language = "unknown".to_string();
        empty.symbols.clear();
        empty.wiring.clear();
        assert_eq!(role_of_ext(&empty, &external_calls), "other");
    }

    #[test]
    fn subsystem_layer_classifies_all_five_topologies() {
        assert_eq!(subsystem_layer(true, 0, 2), "entry");
        assert_eq!(subsystem_layer(true, 0, 0), "entry");
        assert_eq!(subsystem_layer(false, 0, 0), "isolated");
        assert_eq!(subsystem_layer(false, 3, 0), "foundation");
        assert_eq!(subsystem_layer(true, 4, 0), "foundation");
        assert_eq!(subsystem_layer(false, 4, 2), "foundation");
        assert_eq!(subsystem_layer(false, 1, 3), "orchestration");
        assert_eq!(subsystem_layer(false, 0, 2), "orchestration");
        assert_eq!(subsystem_layer(false, 2, 2), "domain");
        assert_eq!(subsystem_layer(false, 1, 1), "domain");
    }

    #[test]
    fn consumer_manifest_emits_layers_directed_coupling_key_exports_and_byte_identical_json() {
        let extractions = vec![
            script_entry("cli/main.py"),
            extract_file("orch/runner.py", "def dispatch():\n    return 1\n"),
            extract_file(
                "domain/order.py",
                "class Order:\n    pass\n\ndef process_order():\n    return Order()\n",
            ),
            extract_file(
                "foundation/store.py",
                "class Store:\n    pass\n\ndef save():\n    pass\n",
            ),
            extract_file("isolated/notes.md", "# Standalone documentation\n"),
        ];
        let edges = vec![
            // cli -> orch (cli: entry, fan_in=0, fan_out=1)
            call_edge("cli/main.py", "orch/runner.py"),
            // orch -> domain, orch -> foundation (orch: orchestration, fan_in=1, fan_out=2)
            call_edge("orch/runner.py", "domain/order.py"),
            call_edge("orch/runner.py", "foundation/store.py"),
            // domain -> foundation (domain: domain, fan_in=1, fan_out=1; foundation: foundation, fan_in=2, fan_out=0)
            call_edge("domain/order.py", "foundation/store.py"),
        ];
        let communities = vec![
            CommunityReport {
                community_id: 0,
                name: "c0".into(),
                members: vec!["cli/main.py".into()],
                cohesion_score: 1.0,
                ..Default::default()
            },
            CommunityReport {
                community_id: 1,
                name: "c1".into(),
                members: vec!["orch/runner.py".into()],
                cohesion_score: 1.0,
                ..Default::default()
            },
            CommunityReport {
                community_id: 2,
                name: "c2".into(),
                members: vec!["domain/order.py".into()],
                cohesion_score: 1.0,
                ..Default::default()
            },
            CommunityReport {
                community_id: 3,
                name: "c3".into(),
                members: vec!["foundation/store.py".into()],
                cohesion_score: 1.0,
                ..Default::default()
            },
            CommunityReport {
                community_id: 4,
                name: "c4".into(),
                members: vec!["isolated/notes.md".into()],
                cohesion_score: 1.0,
                ..Default::default()
            },
        ];
        let mut analysis = empty_analysis();
        analysis.total_files = extractions.len();
        analysis.communities = communities;

        let fresh = freshness();
        let lean = lean_manifest(&extractions, &analysis, fresh.clone());
        let first_json = consumer_manifest_json(
            &extractions,
            &analysis,
            &fresh,
            &lean,
            &edges,
            &crate::inventory::RepoInventory::unavailable("fixture"),
            None,
            None,
        );
        let second_json = consumer_manifest_json(
            &extractions,
            &analysis,
            &fresh,
            &lean,
            &edges,
            &crate::inventory::RepoInventory::unavailable("fixture"),
            None,
            None,
        );
        assert_eq!(
            first_json, second_json,
            "two consecutive builds of the same generation must be byte-identical"
        );

        let map: Value = serde_json::from_str(&first_json).expect("valid JSON");
        let by_area = |area: &str| -> &Value {
            map["subsystems"]
                .as_array()
                .expect("subsystems")
                .iter()
                .find(|s| s["area"] == area)
                .unwrap_or_else(|| panic!("missing subsystem {area}"))
        };

        let cli = by_area("cli");
        assert_eq!(cli["layer"], json!("entry"));
        assert_eq!(cli["depends_on"], json!(["orch"]));
        assert_eq!(cli["depended_by"], json!([]));

        let orch = by_area("orch");
        assert_eq!(orch["layer"], json!("orchestration"));
        assert_eq!(orch["depends_on"], json!(["domain", "foundation"]));
        assert_eq!(orch["depended_by"], json!(["cli"]));
        assert_eq!(
            orch["role_files"]["services"],
            json!(["orch/runner.py"]),
            "coordinating calls to 2 external subsystems classifies as services"
        );

        let domain = by_area("domain");
        assert_eq!(domain["layer"], json!("domain"));
        assert_eq!(domain["depends_on"], json!(["foundation"]));
        assert_eq!(domain["depended_by"], json!(["orch"]));
        assert_eq!(domain["key_exports"], json!(["Order", "process_order"]));
        let domain_summary = domain["summary"].as_str().unwrap();
        assert!(domain_summary.starts_with("domain: domain layer, "));
        assert!(domain_summary.contains("exports: Order, process_order"));
        assert!(domain_summary.contains("depends on 1, depended on by 1"));

        let foundation = by_area("foundation");
        assert_eq!(foundation["layer"], json!("foundation"));
        assert_eq!(foundation["depends_on"], json!([]));
        assert_eq!(foundation["depended_by"], json!(["domain", "orch"]));

        let isolated = by_area("isolated");
        assert_eq!(isolated["layer"], json!("isolated"));
        assert_eq!(isolated["role_files"]["docs"], json!(["isolated/notes.md"]));
        assert!(isolated["summary"]
            .as_str()
            .unwrap()
            .contains("depends on 0, depended on by 0"));
    }

    #[test]
    fn area_adjacency_projects_two_hop_contract_couplings_without_raw_prefixes() {
        use devmap_resolve::model::Resolution;
        use std::sync::Arc;

        let go_file = "backend/go_orchestrator/dc/example/wire.go";
        let rust_file = "rust/example-cli/src/cli_json.rs";
        let contract = "contract:protocols/example/wire.v1.json";

        let lookup_areas = vec![
            "backend/go_orchestrator/dc/example".to_string(),
            "rust/example-cli".to_string(),
        ];
        let file_paths: BTreeSet<&str> = [go_file, rust_file].into_iter().collect();
        let edges = vec![
            ResolvedEdge::resolved(
                contract.to_string(),
                contract.to_string(),
                contract.to_string(),
                contract.to_string(),
                EdgeKind::Defines,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.to_string(),
                    target_file: contract.to_string(),
                }),
                None,
            ),
            ResolvedEdge::resolved(
                go_file.to_string(),
                contract.to_string(),
                go_file.to_string(),
                contract.to_string(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.to_string(),
                    target_file: contract.to_string(),
                }),
                None,
            ),
            ResolvedEdge::resolved(
                rust_file.to_string(),
                contract.to_string(),
                rust_file.to_string(),
                contract.to_string(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.to_string(),
                    target_file: contract.to_string(),
                }),
                None,
            ),
        ];

        let coupling = area_adjacency(&lookup_areas, &file_paths, &edges, None);
        assert_eq!(coupling.unresolved_endpoints, 0);
        assert!(
            coupling.adjacency["backend/go_orchestrator/dc/example"]
                .contains_key("rust/example-cli"),
            "Go area must list Rust area as neighbor: {:?}",
            coupling.adjacency
        );
        assert!(
            coupling.adjacency["rust/example-cli"]
                .contains_key("backend/go_orchestrator/dc/example"),
            "Rust area must list Go area as neighbor: {:?}",
            coupling.adjacency
        );
        for (area, neighbors) in &coupling.adjacency {
            assert!(!area.starts_with("contract:"), "raw prefix leaked: {area}");
            for n in neighbors.keys() {
                assert!(!n.starts_with("contract:"), "raw prefix leaked: {n}");
            }
        }
        assert!(
            coupling.handoffs["backend/go_orchestrator/dc/example"]
                .contains_key(&(go_file, rust_file)),
            "handoff must project to concrete indexed member files: {:?}",
            coupling.handoffs
        );
        assert!(
            coupling.handoffs["rust/example-cli"].contains_key(&(rust_file, go_file)),
            "symmetric handoff must project to concrete indexed member files: {:?}",
            coupling.handoffs
        );
        assert!(
            coupling.contract_handoffs["backend/go_orchestrator/dc/example"]
                .contains(&(go_file, rust_file)),
            "contract handoff must be recorded for prioritization"
        );
    }

    #[test]
    fn contract_handoff_survives_subsystem_handoff_cap() {
        use devmap_resolve::model::Resolution;
        use std::sync::Arc;

        let mut extractions = vec![
            extract_file("go/svc/main.go", "package svc\nfunc Main() {}\n"),
            extract_file("rust/cli/main.rs", "fn main() {}\n"),
        ];
        let mut edges = Vec::new();
        // Add more than SUBSYSTEM_HANDOFF_CAP high-weight intra-language handoffs
        // leaving `go/svc` to `go/util`.
        for i in 0..(SUBSYSTEM_HANDOFF_CAP + 4) {
            let target = format!("go/util/helper_{i:02}.go");
            extractions.push(extract_file(&target, "package util\nfunc H() {}\n"));
            for _ in 0..5 {
                edges.push(ResolvedEdge::resolved(
                    "go/svc/main.go".to_string(),
                    target.clone(),
                    "go/svc/main.go".to_string(),
                    target.clone(),
                    EdgeKind::Calls,
                    Arc::new(Resolution::Structural {
                        target_symbol: target.clone(),
                        target_file: target.clone(),
                    }),
                    None,
                ));
            }
        }
        // Add a single shared contract connecting `go/svc/main.go` and `rust/cli/main.rs`.
        let contract = "contract:protocols/example/wire.v1.json".to_string();
        for endpoint in ["go/svc/main.go", "rust/cli/main.rs"] {
            edges.push(ResolvedEdge::resolved(
                endpoint.to_string(),
                contract.clone(),
                endpoint.to_string(),
                contract.clone(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.clone(),
                    target_file: contract.clone(),
                }),
                None,
            ));
        }

        let mut analysis = empty_analysis();
        analysis.communities = vec![
            CommunityReport {
                community_id: 0,
                name: "go-svc".to_string(),
                members: vec!["go/svc/main.go".to_string()],
                cohesion_score: 1.0,
                dominant_area: None,
                member_centrality: Vec::new(),
                ..Default::default()
            },
            CommunityReport {
                community_id: 1,
                name: "rust-cli".to_string(),
                members: vec!["rust/cli/main.rs".to_string()],
                cohesion_score: 1.0,
                dominant_area: None,
                member_centrality: Vec::new(),
                ..Default::default()
            },
        ];

        let value = consumer_json(&extractions, &analysis, &edges);
        let go_sub = value["subsystems"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["area"] == "go/svc")
            .expect("go/svc subsystem");
        let handoffs: Vec<&str> = go_sub["handoff_paths"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(handoffs.len(), SUBSYSTEM_HANDOFF_CAP);
        assert!(
            handoffs.contains(&"go/svc/main.go -> rust/cli/main.rs"),
            "contract-mediated handoff must survive SUBSYSTEM_HANDOFF_CAP: {handoffs:?}"
        );
    }

    #[test]
    fn area_adjacency_filters_test_paths_from_contract_projection() {
        use devmap_resolve::model::Resolution;
        use std::sync::Arc;

        let go_prod = "backend/go_orchestrator/dc/example/wire.go";
        let go_test = "backend/go_orchestrator/dc/example/wire_contract_test.go";
        let rust_prod = "rust/example-cli/src/cli_json.rs";
        let rust_test = "rust/other-cli/tests/cli_json_contract.rs";
        let contract = "contract:protocols/example/wire.v1.json";

        let lookup_areas = vec![
            "backend/go_orchestrator/dc/example".to_string(),
            "rust/example-cli".to_string(),
            "rust/other-cli".to_string(),
        ];
        let file_paths: BTreeSet<&str> = [go_prod, go_test, rust_prod, rust_test]
            .into_iter()
            .collect();
        let make_dep = |src: &str| {
            ResolvedEdge::resolved(
                src.to_string(),
                contract.to_string(),
                src.to_string(),
                contract.to_string(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.to_string(),
                    target_file: contract.to_string(),
                }),
                None,
            )
        };
        let edges = vec![
            make_dep(go_prod),
            make_dep(go_test),
            make_dep(rust_prod),
            make_dep(rust_test),
        ];

        let coupling = area_adjacency(&lookup_areas, &file_paths, &edges, None);
        assert!(
            coupling.adjacency["backend/go_orchestrator/dc/example"]
                .contains_key("rust/example-cli"),
            "production contract pair must still project: {:?}",
            coupling.adjacency
        );
        assert!(
            !coupling.adjacency["backend/go_orchestrator/dc/example"]
                .contains_key("rust/other-cli"),
            "test-only contract consumer must not appear as a neighbor: {:?}",
            coupling.adjacency
        );
        assert!(
            !coupling.adjacency.contains_key("rust/other-cli"),
            "area whose only contract member is a test file must have no projected neighbors: {:?}",
            coupling.adjacency
        );
        assert!(
            coupling.handoffs["backend/go_orchestrator/dc/example"]
                .contains_key(&(go_prod, rust_prod)),
            "production contract handoff must remain intact: {:?}",
            coupling.handoffs
        );
        for pairs in coupling.handoffs.values() {
            for &(from, to) in pairs.keys() {
                assert!(
                    !devmap_extract::languages::is_test_path(from)
                        && !devmap_extract::languages::is_test_path(to),
                    "test path leaked into handoffs: {from} -> {to}"
                );
            }
        }
        for pairs in coupling.contract_handoffs.values() {
            for &(from, to) in pairs {
                assert!(
                    !devmap_extract::languages::is_test_path(from)
                        && !devmap_extract::languages::is_test_path(to),
                    "test path leaked into contract_handoffs: {from} -> {to}"
                );
            }
        }
    }

    #[test]
    fn test_contract_handoffs_do_not_displace_production_handoffs_at_cap() {
        use devmap_resolve::model::Resolution;
        use std::sync::Arc;

        let mut extractions = vec![
            extract_file("go/svc/main.go", "package svc\nfunc Main() {}\n"),
            extract_file("go/svc/wire_test.go", "package svc\nfunc TestWire() {}\n"),
        ];
        let mut edges = Vec::new();
        // Fill exactly SUBSYSTEM_HANDOFF_CAP genuine production handoffs from `go/svc` to `go/util`.
        for i in 0..SUBSYSTEM_HANDOFF_CAP {
            let target = format!("go/util/helper_{i:02}.go");
            extractions.push(extract_file(&target, "package util\nfunc H() {}\n"));
            edges.push(ResolvedEdge::resolved(
                "go/svc/main.go".to_string(),
                target.clone(),
                "go/svc/main.go".to_string(),
                target.clone(),
                EdgeKind::Calls,
                Arc::new(Resolution::Structural {
                    target_symbol: target.clone(),
                    target_file: target.clone(),
                }),
                None,
            ));
        }
        // Add several test-only contract edges from `go/svc/wire_test.go` to other test areas.
        for i in 0..4 {
            let other_test = format!("rust/other_{i}/tests/contract.rs");
            extractions.push(extract_file(&other_test, "fn check() {}\n"));
            let contract = format!("contract:protocols/example/c_{i}.v1.json");
            for endpoint in ["go/svc/wire_test.go", other_test.as_str()] {
                edges.push(ResolvedEdge::resolved(
                    endpoint.to_string(),
                    contract.clone(),
                    endpoint.to_string(),
                    contract.clone(),
                    EdgeKind::DependsOn,
                    Arc::new(Resolution::Structural {
                        target_symbol: contract.clone(),
                        target_file: contract.clone(),
                    }),
                    None,
                ));
            }
        }

        let mut analysis = empty_analysis();
        analysis.communities = vec![CommunityReport {
            community_id: 0,
            name: "go-svc".to_string(),
            members: vec!["go/svc/main.go".to_string()],
            cohesion_score: 1.0,
            dominant_area: None,
            member_centrality: Vec::new(),
            ..Default::default()
        }];

        let value = consumer_json(&extractions, &analysis, &edges);
        let go_sub = value["subsystems"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["area"] == "go/svc")
            .expect("go/svc subsystem");
        let handoffs: Vec<&str> = go_sub["handoff_paths"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(handoffs.len(), SUBSYSTEM_HANDOFF_CAP);
        for i in 0..SUBSYSTEM_HANDOFF_CAP {
            let expected = format!("go/svc/main.go -> go/util/helper_{i:02}.go");
            assert!(
                handoffs.contains(&expected.as_str()),
                "production handoff {expected} was displaced by test contract: {handoffs:?}"
            );
        }
    }

    #[test]
    fn tiered_manifest_separates_production_from_auxiliary_and_tags_cross_tier_handoffs() {
        use devmap_resolve::model::Resolution;
        use std::sync::Arc;

        let extractions = vec![
            extract_file(
                "antigravity/config/cfg.py",
                "def load_cfg():\n    return 1\n",
            ),
            extract_file(
                "backend/contracts/schema.py",
                "def validate():\n    return True\n",
            ),
            extract_file(
                "protocols/test-paths/rules.py",
                "def check():\n    return True\n",
            ),
            extract_file(
                "benchmarks/agenttokens/run.py",
                "def run_bench():\n    return 0\n",
            ),
            extract_file(
                "docs/devmap/design/probes/rust-type-paths/probe.py",
                "def probe():\n    return 0\n",
            ),
            extract_file(
                ".github/actions/setup/index.js",
                "export function setup() { return 1; }\n",
            ),
            extract_file("rust/fuzz/fuzz_targets/parse.rs", "pub fn fuzz() {}\n"),
            extract_file(
                "rust/vendor/grammars/cobol/parser.c",
                "int parse(void) { return 0; }\n",
            ),
        ];

        // Cross-tier edge: production `backend/contracts/schema.py` -> auxiliary probe
        let edges = vec![ResolvedEdge::resolved(
            "backend/contracts/schema.py".to_string(),
            "docs/devmap/design/probes/rust-type-paths/probe.py".to_string(),
            "backend/contracts/schema.py::validate".to_string(),
            "docs/devmap/design/probes/rust-type-paths/probe.py::probe".to_string(),
            EdgeKind::Calls,
            Arc::new(Resolution::Structural {
                target_symbol: "probe".to_string(),
                target_file: "docs/devmap/design/probes/rust-type-paths/probe.py".to_string(),
            }),
            None,
        )];

        let mut analysis = empty_analysis();
        analysis.communities = extractions
            .iter()
            .enumerate()
            .map(|(i, ext)| CommunityReport {
                community_id: i as u32,
                name: format!("c-{i}"),
                members: vec![ext.file_path.clone()],
                cohesion_score: 1.0,
                ..Default::default()
            })
            .collect();

        let value = consumer_json(&extractions, &analysis, &edges);
        assert_eq!(
            value["meta"]["devmap_rust"]["auxiliary_areas_computed"],
            true
        );

        let prod_areas: Vec<&str> = value["subsystems"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["area"].as_str())
            .collect();
        assert_eq!(
            prod_areas.len(),
            3,
            "only production areas in subsystems: {prod_areas:?}"
        );
        assert!(prod_areas.contains(&"antigravity/config"));
        assert!(prod_areas.contains(&"backend/contracts"));
        assert!(prod_areas.contains(&"protocols/test-paths"));

        let aux = value["auxiliary_areas"].as_array().unwrap();
        assert_eq!(
            aux.len(),
            5,
            "all 5 non-production areas in auxiliary_areas: {aux:?}"
        );
        let aux_by_area: BTreeMap<&str, &str> = aux
            .iter()
            .map(|a| (a["area"].as_str().unwrap(), a["category"].as_str().unwrap()))
            .collect();
        assert_eq!(
            aux_by_area.get("benchmarks/agenttokens"),
            Some(&"benchmark")
        );
        assert_eq!(
            aux_by_area.get("docs/devmap/design/probes/rust-type-paths"),
            Some(&"probe")
        );
        assert_eq!(
            aux_by_area.get(".github/actions/setup"),
            Some(&"hidden_config")
        );
        assert_eq!(aux_by_area.get("rust/fuzz/fuzz_targets"), Some(&"fuzz"));
        assert_eq!(
            aux_by_area.get("rust/vendor/grammars/cobol"),
            Some(&"vendored")
        );

        assert_eq!(value["liveness_meta"]["subsystems"]["shown"], 3);
        assert_eq!(value["liveness_meta"]["subsystems"]["total"], 3);
        assert_eq!(value["liveness_meta"]["auxiliary_areas"]["shown"], 5);
        assert_eq!(value["liveness_meta"]["auxiliary_areas"]["total"], 5);
        assert_eq!(
            value["liveness_meta"]["auxiliary_areas"]["truncated"],
            false
        );

        // Verify cross-tier handoff is tagged on `backend/contracts`.
        let contracts = value["subsystems"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["area"] == "backend/contracts")
            .unwrap();
        let cross_tier = contracts["cross_tier_handoffs"].as_array().unwrap();
        assert_eq!(cross_tier.len(), 1);
        assert_eq!(
            cross_tier[0]["target_area"],
            "docs/devmap/design/probes/rust-type-paths"
        );
        assert_eq!(cross_tier[0]["target_tier"], "auxiliary");
        assert_eq!(cross_tier[0]["target_category"], "probe");
    }

    #[test]
    fn tied_communities_rank_by_coupling_then_public_symbols_before_lexical_area() {
        use devmap_resolve::model::Resolution;
        use std::sync::Arc;

        // Three 1-file production communities:
        // - `aaa/low.py`: 0 coupling, 1 public symbol (alphabetically first)
        // - `mmm/syms.py`: 0 coupling, 3 public symbols
        // - `zzz/coupled.py`: 2 cross-area couplings, 1 public symbol (alphabetically last)
        let extractions = vec![
            extract_file("aaa/low.py", "def one():\n    return 1\n"),
            extract_file(
                "mmm/syms.py",
                "def a():\n    return 1\ndef b():\n    return 2\ndef c():\n    return 3\n",
            ),
            extract_file("zzz/coupled.py", "def entry():\n    return 1\n"),
            extract_file("peer/target.py", "def target():\n    return 1\n"),
        ];
        let edges = vec![
            ResolvedEdge::resolved(
                "zzz/coupled.py".to_string(),
                "peer/target.py".to_string(),
                "zzz/coupled.py::entry".to_string(),
                "peer/target.py::target".to_string(),
                EdgeKind::Calls,
                Arc::new(Resolution::Structural {
                    target_symbol: "target".to_string(),
                    target_file: "peer/target.py".to_string(),
                }),
                None,
            ),
            ResolvedEdge::resolved(
                "zzz/coupled.py".to_string(),
                "peer/target.py".to_string(),
                "zzz/coupled.py::entry".to_string(),
                "peer/target.py::target".to_string(),
                EdgeKind::References,
                Arc::new(Resolution::Structural {
                    target_symbol: "target".to_string(),
                    target_file: "peer/target.py".to_string(),
                }),
                None,
            ),
        ];
        let mut analysis = empty_analysis();
        analysis.communities = ["aaa/low.py", "mmm/syms.py", "zzz/coupled.py"]
            .iter()
            .enumerate()
            .map(|(i, path)| CommunityReport {
                community_id: i as u32,
                name: format!("c-{i}"),
                members: vec![(*path).to_string()],
                cohesion_score: 1.0,
                ..Default::default()
            })
            .collect();

        let value = consumer_json(&extractions, &analysis, &edges);
        let ordered: Vec<&str> = value["subsystems"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["area"].as_str())
            .collect();
        assert_eq!(ordered, vec!["zzz", "mmm", "aaa"]);
    }

    #[test]
    fn auxiliary_areas_enforce_independent_cap_without_evicting_production() {
        let mut extractions = Vec::new();
        let mut communities = Vec::new();
        let mut id = 0u32;
        // 70 auxiliary communities (exceeds CONSUMER_AUXILIARY_AREA_CAP = 64)
        for i in 0..(CONSUMER_AUXILIARY_AREA_CAP + 6) {
            let path = format!("benchmarks/suite_{i:03}/run.py");
            extractions.push(extract_file(&path, "def bench():\n    return 1\n"));
            communities.push(CommunityReport {
                community_id: id,
                name: format!("aux-{i}"),
                members: vec![path],
                cohesion_score: 1.0,
                ..Default::default()
            });
            id += 1;
        }
        // 5 production communities
        for i in 0..5 {
            let path = format!("prod/mod_{i:02}/lib.py");
            extractions.push(extract_file(&path, "def work():\n    return 1\n"));
            communities.push(CommunityReport {
                community_id: id,
                name: format!("prod-{i}"),
                members: vec![path],
                cohesion_score: 1.0,
                ..Default::default()
            });
            id += 1;
        }
        let mut analysis = empty_analysis();
        analysis.communities = communities;
        let value = consumer_json(&extractions, &analysis, &[]);

        assert_eq!(value["subsystems"].as_array().unwrap().len(), 5);
        assert_eq!(value["liveness_meta"]["subsystems"]["shown"], 5);
        assert_eq!(value["liveness_meta"]["subsystems"]["total"], 5);
        assert_eq!(value["liveness_meta"]["subsystems"]["truncated"], false);

        assert_eq!(
            value["auxiliary_areas"].as_array().unwrap().len(),
            CONSUMER_AUXILIARY_AREA_CAP
        );
        assert_eq!(
            value["liveness_meta"]["auxiliary_areas"]["shown"],
            CONSUMER_AUXILIARY_AREA_CAP
        );
        assert_eq!(
            value["liveness_meta"]["auxiliary_areas"]["total"],
            CONSUMER_AUXILIARY_AREA_CAP + 6
        );
        assert_eq!(value["liveness_meta"]["auxiliary_areas"]["truncated"], true);
    }

    #[test]
    fn consumer_manifest_exports_detailed_unwired_and_unreachable_metadata() {
        let orphan = extract_file("src/orphan.py", "def unused():\n    return 1\n");
        let mut analysis = empty_analysis();
        analysis.dead_clusters.unreachable_files = vec!["src/cycle.py".to_string()];
        analysis.dead_clusters.unreachable_files_detailed =
            vec![devmap_analyze::UnreachableFileEntry {
                path: "src/cycle.py".to_string(),
                confidence: 0.5,
                cluster_id: Some(1),
            }];

        let value = consumer_json(&[orphan], &analysis, &[]);
        assert_eq!(value["unwired_candidates"], json!(["src/orphan.py"]));
        let unwired_detailed = value["unwired_candidates_detailed"]
            .as_array()
            .expect("unwired_candidates_detailed array");
        assert_eq!(unwired_detailed.len(), 1);
        assert_eq!(unwired_detailed[0]["path"], json!("src/orphan.py"));
        assert!(
            unwired_detailed[0]["confidence"].as_f64().unwrap_or(0.0) > 0.0,
            "expected non-zero unwired confidence: {:?}",
            unwired_detailed[0]
        );
        assert_eq!(unwired_detailed[0]["reason"], json!("direct_zero_inbound"));

        assert_eq!(value["unreachable_files"], json!(["src/cycle.py"]));
        let unreach_detailed = value["unreachable_files_detailed"]
            .as_array()
            .expect("unreachable_files_detailed array");
        assert_eq!(unreach_detailed.len(), 1);
        assert_eq!(unreach_detailed[0]["path"], json!("src/cycle.py"));
        assert!((unreach_detailed[0]["confidence"].as_f64().unwrap() - 0.5).abs() < 1e-5);
        assert_eq!(unreach_detailed[0]["cluster_id"], json!(1));
    }
}
