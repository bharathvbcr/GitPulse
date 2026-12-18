//! The Dev Map preview: a self-contained `.devcouncil/map.html`.
//!
//! Reads the `repo_map.json` this crate's [`crate::manifest`] writes and
//! renders one offline page — no network, no CDN, the shared code-map page
//! script inlined (see [`crate::page`]). It supersedes the Python renderer that used to live at
//! `src/devcouncil/indexing/map_viz.py`, and the stub
//! `render_subsystem_map_html` it replaced in [`crate::artifacts`].
//!
//! Two things the old page could not say, and this one does:
//!
//! * **Language.** Nodes were coloured by hashing the area name, which encodes
//!   nothing. They now carry the subsystem's dominant language in GitHub
//!   Linguist's own colour (see [`crate::linguist`]), and every subsystem
//!   carries the full histogram behind it.
//! * **Coverage.** The map's subsystems are a *selected* set, not a partition —
//!   on this repository 14 of 227 areas, holding 236 of 1503 indexed files. The
//!   old page drew the 14 circles and said nothing about the other 84%. The
//!   header now carries both numbers, and the repo-wide language bar is built
//!   from every indexed file rather than from the covered slice.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::artifacts::{write_atomic, ArtifactFingerprint};
use crate::linguist::{palette, LINGUIST_VERSION, NEUTRAL_COLOR};

/// Liveness lists run to tens of thousands; the page shows a sample and says so.
const LIVENESS_CAP: usize = 256;
const ROLE_FILES_CAP: usize = 24;
const ENTRY_CRITICAL_CAP: usize = 40;
/// Languages listed per subsystem before the tail folds into "Other".
const SUBSYSTEM_LANG_CAP: usize = 8;
/// Languages in the repo-wide bar before the tail folds into "Other".
const REPO_LANG_CAP: usize = 32;
/// Unplaceable handoff texts listed in the payload, across every subsystem.
/// The total and the per-subsystem counts are never capped.
pub(crate) const UNRESOLVED_HANDOFF_CAP: usize = 100;

pub(crate) struct UnresolvedHandoffSummary {
    pub listed: Vec<Value>,
    pub total: usize,
    pub by_subsystem: Map<String, Value>,
}

pub(crate) fn summarize_unresolved_handoffs(
    mut unresolved: Vec<Value>,
) -> UnresolvedHandoffSummary {
    // Counted before the list is cut: a capped list with no total lets the
    // majority case read as a handful. Per subsystem too, so a detail pane can
    // say "3 of 12" even when the global cap left it none to list.
    let total = unresolved.len();
    let mut by_subsystem_counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (index, row) in unresolved.iter().enumerate() {
        let from = row["from"].as_str().unwrap_or_default().to_string();
        let counts = by_subsystem_counts.entry(from).or_default();
        counts.0 += 1;
        if index < UNRESOLVED_HANDOFF_CAP {
            counts.1 += 1;
        }
    }
    unresolved.truncate(UNRESOLVED_HANDOFF_CAP);
    let by_subsystem: Map<String, Value> = by_subsystem_counts
        .into_iter()
        .map(|(area, (total, listed))| (area, json!({"total": total, "listed": listed})))
        .collect();
    UnresolvedHandoffSummary {
        listed: unresolved,
        total,
        by_subsystem,
    }
}

fn fmt_grouped_usize(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub(crate) fn format_unplaced_note(total: usize, listed: usize) -> String {
    if total == 0 {
        return String::new();
    }
    let base = format!(
        "{} handoff{} unplaced",
        fmt_grouped_usize(total),
        if total == 1 { "" } else { "s" }
    );
    if listed < total {
        format!(
            "{base} ({} of {} listed)",
            fmt_grouped_usize(listed),
            fmt_grouped_usize(total)
        )
    } else {
        base
    }
}

fn as_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn normalize(path: &str) -> String {
    path.replace('\\', "/")
}

fn string_list(value: &Value, key: &str, cap: usize) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .take(cap)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn strip_glob(hint: &str) -> String {
    let text = normalize(hint.trim());
    let text = text.trim_suffix("/*");
    text.trim().trim_matches('/').to_string()
}

/// Longest-prefix / suffix match of a handoff path fragment to a subsystem area.
///
/// Ported from the Python renderer unchanged: handoff text names *files*
/// (`cli/main.py -> executors/*`) while the graph's nodes are areas, so each
/// side has to be resolved to the area that contains it before an edge exists.
pub fn match_area(hint: &str, areas: &[String]) -> Option<String> {
    let cleaned = strip_glob(hint);
    if cleaned.is_empty() {
        return None;
    }
    let area_list: Vec<String> = areas
        .iter()
        .filter(|a| !a.is_empty())
        .map(|a| normalize(a))
        .collect();
    if area_list.iter().any(|a| a == &cleaned) {
        return Some(cleaned);
    }
    let mut best: Option<String> = None;
    let mut best_score: isize = -1;
    for area in &area_list {
        if area == &cleaned
            || area.ends_with(&format!("/{cleaned}"))
            || cleaned.starts_with(&format!("{area}/"))
        {
            let score = if area.contains(&cleaned) || area.ends_with(&cleaned) {
                cleaned.len() as isize
            } else {
                area.len() as isize
            };
            if score > best_score {
                best_score = score;
                best = Some(area.clone());
            }
            continue;
        }
        let parts: Vec<&str> = area.split('/').collect();
        for i in 0..parts.len() {
            let suffix = parts[i..].join("/");
            if cleaned == suffix
                || cleaned.starts_with(&format!("{suffix}/"))
                || suffix.starts_with(&format!("{cleaned}/"))
            {
                let score = suffix.len() as isize;
                if score > best_score {
                    best_score = score;
                    best = Some(area.clone());
                }
            }
        }
    }
    best
}

/// Parse `A -> B` handoff text into `(source area, target area, display text)`.
pub fn resolve_handoff(
    handoff: &str,
    areas: &[String],
) -> (Option<String>, Option<String>, String) {
    let raw = handoff.trim().to_string();
    let Some((left, right)) = raw.split_once(" -> ") else {
        return (None, None, raw);
    };
    let src = match_area(left, areas);
    let dst = match_area(right, areas);
    (src, dst, raw)
}

/// `{id: n}` as `[[id, n], …]`, biggest first, ties broken by id.
///
/// Everything past `cap` folds into the `generic` ("Other") bucket rather than
/// being dropped, so the result always re-sums to the input total. A truncated
/// ranking makes every bar built from it quietly describe fewer files than the
/// header beside it claims — which is exactly the bug the first cut of this
/// page shipped: a 32-language cap turned 1503 files into a bar totalling 1486.
fn rank(counts: &BTreeMap<String, usize>, cap: usize) -> Vec<(String, usize)> {
    let mut ordered: Vec<(String, usize)> = counts.iter().map(|(k, v)| (k.clone(), *v)).collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if ordered.len() <= cap {
        return ordered;
    }
    let tail: usize = ordered[cap.saturating_sub(1)..]
        .iter()
        .map(|(_, n)| n)
        .sum();
    let mut merged: BTreeMap<String, usize> =
        ordered[..cap.saturating_sub(1)].iter().cloned().collect();
    if tail > 0 {
        *merged.entry("generic".to_string()).or_insert(0) += tail;
    }
    let mut out: Vec<(String, usize)> = merged.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn pairs_json(ranked: &[(String, usize)]) -> Value {
    Value::Array(
        ranked
            .iter()
            .map(|(id, n)| json!([id, n]))
            .collect::<Vec<_>>(),
    )
}

/// What one pass over `files[]` established.
///
/// Named rather than a 4-tuple because three of the four members are
/// `BTreeMap<String, …>` and a positional return makes them interchangeable at
/// every call site — `by_area` and `repo_languages` are not the same question.
#[derive(Debug, Clone, Default)]
pub struct FileAttribution {
    /// Language histogram per subsystem area.
    pub by_area: BTreeMap<String, BTreeMap<String, usize>>,
    /// Documentation files counted before any display caps, by owning area.
    pub documentation_by_area: BTreeMap<String, usize>,
    /// Language histogram for every indexed file, attributed or not.
    pub repo_languages: BTreeMap<String, usize>,
    /// Kind histogram for every indexed file.
    pub repo_kinds: BTreeMap<String, usize>,
    /// How many files landed inside some subsystem.
    pub attributed: usize,
}

/// Files bucketed by owning subsystem, plus repo-wide language and kind tallies.
///
/// A file belongs to the *longest* subsystem area that prefixes its path, so
/// nested subsystems (`vendor/grammars/cobol` inside
/// `vendor/grammars/cobol/tree_sitter`) each keep their own files instead of
/// the outer one swallowing the inner.
///
/// The repo tallies count every indexed file, attributed or not. Subsystems
/// cover a minority of the tree, and a language bar drawn from the covered
/// slice alone would describe a sixth of the repository while looking like it
/// described all of it.
pub fn attribute_files_to_areas(file_rows: &[Value], areas: &[String]) -> FileAttribution {
    let mut by_area: BTreeMap<String, BTreeMap<String, usize>> = areas
        .iter()
        .map(|area| (area.clone(), BTreeMap::new()))
        .collect();
    let mut repo_languages: BTreeMap<String, usize> = BTreeMap::new();
    let mut repo_kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut attributed = 0usize;
    let mut documentation_by_area = BTreeMap::new();

    // Longest first so the first prefix hit is the most specific one.
    let mut ordered: Vec<&String> = areas.iter().filter(|a| !a.is_empty()).collect();
    ordered.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    for row in file_rows {
        let path = normalize(row.get("path").and_then(Value::as_str).unwrap_or_default());
        if path.is_empty() {
            continue;
        }
        let language = {
            let raw = row
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if raw.is_empty() {
                "generic".to_string()
            } else {
                raw
            }
        };
        *repo_languages.entry(language.clone()).or_insert(0) += 1;
        let kind = row
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !kind.is_empty() {
            *repo_kinds.entry(kind).or_insert(0) += 1;
        }
        for area in &ordered {
            if path == **area || path.starts_with(&format!("{area}/")) {
                *by_area
                    .get_mut(*area)
                    .expect("every area seeded above")
                    .entry(language)
                    .or_insert(0) += 1;
                attributed += 1;
                if crate::viz::is_documentation(row) {
                    *documentation_by_area.entry((*area).clone()).or_insert(0) += 1;
                }
                break;
            }
        }
    }
    FileAttribution {
        by_area,
        documentation_by_area,
        repo_languages,
        repo_kinds,
        attributed,
    }
}

/// Build the preview payload embedded in the page.
///
/// Deliberately excludes `files[]` and `dependents{}`: both are large (1503 and
/// 14k entries here) and neither is needed once the histograms above are
/// derived. The page ships aggregates, not the inventory.
pub fn build_preview_payload(repo_map: &Value) -> Value {
    let empty = Vec::new();
    let subsystems_raw = repo_map
        .get("subsystems")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let auxiliary_raw = repo_map
        .get("auxiliary_areas")
        .and_then(Value::as_array)
        .unwrap_or(&empty);

    let parse_area_entry =
        |sub: &Value, include_category: bool| -> Option<(String, Map<String, Value>)> {
            if !sub.is_object() {
                return None;
            }
            let area = normalize(&as_str(sub, "area"));
            if area.is_empty() {
                return None;
            }

            let mut roles = Map::new();
            if let Some(role_files) = sub.get("role_files").and_then(Value::as_object) {
                for (role, paths) in role_files {
                    if let Some(items) = paths.as_array() {
                        roles.insert(
                            role.clone(),
                            Value::Array(
                                items
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .take(ROLE_FILES_CAP)
                                    .map(|p| Value::String(p.to_string()))
                                    .collect(),
                            ),
                        );
                    }
                }
            }

            let entry_points = string_list(sub, "entry_points", ENTRY_CRITICAL_CAP);
            let boundary_surfaces = boundary_surface_list(sub, ENTRY_CRITICAL_CAP);
            let is_entry = !entry_points.is_empty();
            let is_boundary_hub = !is_entry && !boundary_surfaces.is_empty();

            let mut entry = Map::new();
            entry.insert("id".into(), json!(area));
            entry.insert("area".into(), json!(area));
            entry.insert(
                "name".into(),
                json!(area.rsplit_once('/').map(|(_, n)| n).unwrap_or(&area)),
            );
            if include_category {
                entry.insert("category".into(), json!(as_str(sub, "category")));
            }
            entry.insert("summary".into(), json!(as_str(sub, "summary")));
            entry.insert("entry_points".into(), json!(entry_points));
            entry.insert("boundary_surfaces".into(), Value::Array(boundary_surfaces));
            entry.insert("boundary_hub".into(), json!(is_boundary_hub));
            entry.insert(
                "critical_files".into(),
                json!(string_list(sub, "critical_files", ENTRY_CRITICAL_CAP)),
            );
            entry.insert(
                "neighbors".into(),
                json!(string_list(sub, "neighbors", usize::MAX)
                    .iter()
                    .map(|n| normalize(n))
                    .collect::<Vec<_>>()),
            );
            entry.insert(
                "handoff_paths".into(),
                json!(string_list(sub, "handoff_paths", usize::MAX)),
            );
            entry.insert("role_files".into(), Value::Object(roles));
            Some((area, entry))
        };

    let mut subsystems: Vec<Map<String, Value>> = Vec::new();
    let mut areas: Vec<String> = Vec::new();
    for sub in subsystems_raw {
        if let Some((area, entry)) = parse_area_entry(sub, false) {
            areas.push(area);
            subsystems.push(entry);
        }
    }

    let mut auxiliary_areas: Vec<Map<String, Value>> = Vec::new();
    let mut aux_areas_list: Vec<String> = Vec::new();
    for aux in auxiliary_raw {
        if let Some((area, entry)) = parse_area_entry(aux, true) {
            aux_areas_list.push(area);
            auxiliary_areas.push(entry);
        }
    }

    let mut combined_areas: Vec<String> = areas.clone();
    combined_areas.extend(aux_areas_list.iter().cloned());
    let area_set: BTreeSet<String> = combined_areas.iter().cloned().collect();
    let prod_area_set: BTreeSet<String> = areas.iter().cloned().collect();

    let file_rows = repo_map
        .get("files")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let files = attribute_files_to_areas(file_rows, &combined_areas);
    let in_subsystems_count: usize = prod_area_set
        .iter()
        .map(|area| {
            files
                .by_area
                .get(area)
                .map_or(0, |counts| counts.values().sum())
        })
        .sum();

    for sub in subsystems.iter_mut().chain(auxiliary_areas.iter_mut()) {
        let id = sub["id"].as_str().unwrap_or_default().to_string();
        let counts = files.by_area.get(&id).cloned().unwrap_or_default();
        let total: usize = counts.values().sum();
        let ranked = rank(&counts, SUBSYSTEM_LANG_CAP);
        sub.insert(
            "primary_language".into(),
            json!(ranked.first().map(|(id, _)| id.clone()).unwrap_or_default()),
        );
        sub.insert("languages".into(), pairs_json(&ranked));
        sub.insert("file_count".into(), json!(total));
        sub.insert(
            "documentation".into(),
            json!(total > 0 && files.documentation_by_area.get(&id).copied().unwrap_or(0) == total),
        );
    }

    let nodes: Vec<Value> = subsystems
        .iter()
        .map(|s| {
            let neighbors = s["neighbors"].as_array().map(Vec::len).unwrap_or(0);
            let handoffs = s["handoff_paths"].as_array().map(Vec::len).unwrap_or(0);
            let entries = s["entry_points"].as_array().map(Vec::len).unwrap_or(0);
            let boundaries = s["boundary_surfaces"].as_array().map(Vec::len).unwrap_or(0);
            let is_entry = entries > 0;
            let is_boundary_hub = !is_entry && boundaries > 0;
            json!({
                "id": s["id"],
                "name": s["name"],
                "area": s["area"],
                "summary": s["summary"],
                "val": std::cmp::max(1, neighbors + handoffs + entries + boundaries),
                "file_count": s["file_count"],
                "lang": s["primary_language"],
                "documentation": s["documentation"],
                "entry": is_entry,
                "boundary_hub": is_boundary_hub,
                "boundary_count": boundaries,
            })
        })
        .collect();

    let mut links: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<(String, String, &'static str)> = BTreeSet::new();
    let mut unresolved: Vec<Value> = Vec::new();

    for s in &subsystems {
        let src = s["id"].as_str().unwrap_or_default().to_string();
        for neighbor in s["neighbors"].as_array().unwrap_or(&empty) {
            let neighbor = neighbor.as_str().unwrap_or_default();
            let dst = if area_set.contains(neighbor) {
                Some(neighbor.to_string())
            } else {
                match_area(neighbor, &combined_areas)
            };
            let Some(dst) = dst else { continue };
            if dst == src || !prod_area_set.contains(&dst) {
                continue;
            }
            let key = (src.clone(), dst.clone(), "neighbor");
            let rev = (dst.clone(), src.clone(), "neighbor");
            if seen.contains(&key) || seen.contains(&rev) {
                continue;
            }
            seen.insert(key);
            links.push(json!({"source": src, "target": dst, "kind": "neighbor"}));
        }
        for handoff in s["handoff_paths"].as_array().unwrap_or(&empty) {
            let text = handoff.as_str().unwrap_or_default();
            let (h_src, h_dst, display) = resolve_handoff(text, &combined_areas);
            let mut source = h_src.unwrap_or_else(|| src.clone());
            let Some(h_dst) = h_dst else {
                unresolved.push(json!({"from": src, "text": display}));
                continue;
            };
            if !area_set.contains(&source) {
                source = src.clone();
            }
            if h_dst == source {
                continue;
            }
            if !prod_area_set.contains(&h_dst) {
                // Resolved cleanly to an auxiliary area; keep out of the
                // production node graph links (which only have `nodes` for
                // production subsystems) without marking it unresolved.
                continue;
            }
            let key = (source.clone(), h_dst.clone(), "handoff");
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key);
            links.push(
                json!({"source": source, "target": h_dst, "kind": "handoff", "label": display}),
            );
        }
    }
    let unresolved = summarize_unresolved_handoffs(unresolved);

    let repo_ranked = rank(&files.repo_languages, REPO_LANG_CAP);
    let palette_ids: Vec<&str> = files.repo_languages.keys().map(String::as_str).collect();
    let palette_map: Map<String, Value> = palette(if palette_ids.is_empty() {
        vec!["generic"]
    } else {
        palette_ids
    })
    .into_iter()
    .map(|(id, s)| {
        (
            id,
            json!({"color": s.color, "label": s.label, "official": s.official}),
        )
    })
    .collect();

    let liveness_list = |key: &str| -> Value {
        json!(repo_map
            .get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().take(LIVENESS_CAP).cloned().collect::<Vec<_>>())
            .unwrap_or_default())
    };
    let liveness_count = |key: &str, meta_key: &str| -> Value {
        let available = repo_map
            .get(key)
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let shown = available.min(LIVENESS_CAP);
        let producer = &repo_map["liveness_meta"][meta_key];
        let total = producer["total"].as_u64().filter(|total| {
            producer["shown"].as_u64() == Some(available as u64)
                && *total >= available as u64
                && producer["truncated"].as_bool() == Some(*total > available as u64)
        });
        // A legacy sample provides a lower bound, not proof of the real total.
        let truncated = total
            .map(|total| total > shown as u64)
            .or_else(|| (available > shown).then_some(true));
        json!({"shown": shown, "available": available, "total": total, "truncated": truncated})
    };

    json!({
        "nodes": nodes,
        "links": links,
        "subsystems": subsystems.into_iter().map(Value::Object).collect::<Vec<_>>(),
        "auxiliary_areas": auxiliary_areas.into_iter().map(Value::Object).collect::<Vec<_>>(),
        "unresolved_handoffs": unresolved.listed,
        "unresolved_handoffs_total": unresolved.total,
        "unresolved_handoffs_by_subsystem": unresolved.by_subsystem,
        "liveness": {
            "counts": {
                "entry_roots": liveness_count("entry_roots", "entry_roots"),
                "unwired_candidates": liveness_count("unwired_candidates", "unwired"),
                "unreachable_files": liveness_count("unreachable_files", "unreachable_files"),
                "dead_symbol_candidates": liveness_count("dead_symbol_candidates", "dead_symbol"),
            },
            "entry_roots": liveness_list("entry_roots"),
            "unwired_candidates": liveness_list("unwired_candidates"),
            "unreachable_files": liveness_list("unreachable_files"),
            "dead_symbol_candidates": liveness_list("dead_symbol_candidates"),
            "liveness_unreachable_unreliable": repo_map
                .get("liveness_unreachable_unreliable")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "meta": {
            // Repo-wide, from every indexed file — see `attribute_files_to_areas`.
            "language_totals": pairs_json(&repo_ranked),
            "kind_totals": pairs_json(&rank(&files.repo_kinds, 16)),
            "palette": palette_map,
            "neutral_color": NEUTRAL_COLOR,
            "linguist_version": LINGUIST_VERSION,
            // What share of the tree the subsystems account for. The page
            // prints both numbers; a covered count shown alone reads as the
            // whole repository.
            "coverage": {
                "indexed_total": files.repo_languages.values().sum::<usize>(),
                "in_subsystems": in_subsystems_count,
            },
            "generated_head": as_str(repo_map, "generated_head"),
            "graph_html": "graph/graph.html",
            "handoff_paths_computed": handoff_paths_computed(repo_map),
            "role_files_computed": role_files_computed(repo_map),
            "boundary_surfaces_computed": boundary_surfaces_computed(repo_map),
            "auxiliary_areas_computed": auxiliary_areas_computed(repo_map),
        },
    })
}

fn boundary_surface_list(sub: &Value, cap: usize) -> Vec<Value> {
    sub.get("boundary_surfaces")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    let path = obj.get("path")?.as_str()?.trim();
                    if path.is_empty() {
                        return None;
                    }
                    let cross_area_callers = obj
                        .get("cross_area_callers")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let public_symbols = obj
                        .get("public_symbols")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    Some(json!({
                        "path": path,
                        "cross_area_callers": cross_area_callers,
                        "public_symbols": public_symbols,
                    }))
                })
                .take(cap)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether this map carries evidence that handoff paths were derived at all.
///
/// The producer's marker, or one non-empty list anywhere in `subsystems`. The
/// kernel emitted `"handoff_paths": []` as a literal for the whole life of the
/// field, so on an older map an empty field means "this producer does not
/// compute it", not "nothing here crosses a boundary". The page has to say
/// which, or the detail pane's "(none)" is a claim it cannot support.
fn handoff_paths_computed(repo_map: &Value) -> bool {
    marker_or_evidence(repo_map, "handoff_paths_computed", |sub| {
        sub.get("handoff_paths")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
    })
}

/// The same two claims for `role_files`, which carried the identical defect.
fn role_files_computed(repo_map: &Value) -> bool {
    marker_or_evidence(repo_map, "role_files_computed", |sub| {
        sub.get("role_files")
            .and_then(Value::as_object)
            .is_some_and(|roles| !roles.is_empty())
    })
}

/// Whether this map carries evidence that `boundary_surfaces` were derived.
fn boundary_surfaces_computed(repo_map: &Value) -> bool {
    marker_or_evidence(repo_map, "boundary_surfaces_computed", |sub| {
        sub.get("boundary_surfaces")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
    })
}

/// Whether this map carries evidence that `auxiliary_areas` were computed.
fn auxiliary_areas_computed(repo_map: &Value) -> bool {
    let marked = repo_map
        .get("meta")
        .and_then(|m| m.get("devmap_rust"))
        .and_then(|m| m.get("auxiliary_areas_computed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if marked {
        return true;
    }
    repo_map
        .get("auxiliary_areas")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

fn marker_or_evidence(repo_map: &Value, marker: &str, has_evidence: fn(&Value) -> bool) -> bool {
    let marked = repo_map
        .get("meta")
        .and_then(|m| m.get("devmap_rust"))
        .and_then(|m| m.get(marker))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if marked {
        return true;
    }
    repo_map
        .get("subsystems")
        .and_then(Value::as_array)
        .is_some_and(|subs| subs.iter().any(has_evidence))
}

/// Render the self-contained preview page for a `repo_map.json` document.
pub fn render_map_preview_html(repo_map: &Value, fingerprint: &ArtifactFingerprint) -> String {
    let payload = build_preview_payload(repo_map);
    // The same shell the code graph uses; this page differs only in its
    // payload, which the page script tells apart by its `subsystems` list.
    crate::page::render_shell(
        "DevCouncil Repo Map",
        Some(&format!("fingerprint:{}", fingerprint.fingerprint)),
        &payload,
    )
}

/// Derive the artifact fingerprint from the map's own freshness stamps.
///
/// Both artifacts of one build then agree about how fresh they are, and
/// [`crate::artifacts::should_regenerate`] can skip an unchanged rewrite.
pub fn fingerprint_for(repo_map: &Value) -> ArtifactFingerprint {
    let head = as_str(repo_map, "generated_head");
    let content = as_str(repo_map, "content_fingerprint");
    let indexed = as_str(repo_map, "indexed_hash");
    ArtifactFingerprint {
        generated_head: head.clone(),
        built_at: 0,
        fingerprint: format!("map-preview:{head}:{indexed}:{content}"),
    }
}

/// Read `repo_map.json`, render the preview, write it atomically.
///
/// Returns the output path. A missing or unreadable map is an error rather
/// than an empty page: "no subsystems" and "no map" are different answers and
/// the caller has to be able to tell them apart.
pub fn write_map_preview(repo_map_path: &Path, output: &Path) -> anyhow::Result<PathBuf> {
    let text = std::fs::read_to_string(repo_map_path).map_err(|err| {
        anyhow::anyhow!(
            "cannot read repo map at {}: {err} (run `devmap manifest` first)",
            repo_map_path.display()
        )
    })?;
    let repo_map: Value = serde_json::from_str(&text)
        .map_err(|err| anyhow::anyhow!("{} is not valid JSON: {err}", repo_map_path.display()))?;
    let fingerprint = fingerprint_for(&repo_map);
    let html = render_map_preview_html(&repo_map, &fingerprint);
    write_atomic(output, html.as_bytes())?;
    Ok(output.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_map() -> Value {
        json!({
            "generated_head": "abc1234",
            "languages": ["python", "rust"],
            "files": [
                {"path": "src/cli/main.py", "area": "src/cli", "kind": "module", "language": "python"},
                {"path": "src/cli/util.py", "area": "src/cli", "kind": "module", "language": "python"},
                {"path": "src/cli/run.sh", "area": "src/cli", "kind": "script", "language": "shell"},
                {"path": "crates/core/lib.rs", "area": "crates/core", "kind": "module", "language": "rust"},
                {"path": "docs/README.md", "area": "docs", "kind": "doc", "language": "markdown"},
            ],
            "subsystems": [
                {
                    "area": "src/cli",
                    "summary": "CLI surface",
                    "entry_points": ["src/cli/main.py"],
                    "critical_files": ["src/cli/main.py"],
                    "neighbors": ["crates/core"],
                    "handoff_paths": ["cli/main.py -> core/lib.rs"],
                    "role_files": {"entrypoints": ["src/cli/main.py"]},
                },
                {
                    "area": "crates/core",
                    "summary": "Core",
                    "entry_points": [],
                    "critical_files": [],
                    "neighbors": ["src/cli"],
                    "handoff_paths": [],
                    "role_files": {},
                },
            ],
            "dependents": {"src/cli/main.py": ["x"]},
            "entry_roots": ["src/cli/main.py"],
            "unwired_candidates": vec!["a.py"; 400],
            "unreachable_files": [],
            "dead_symbol_candidates": [],
            "liveness_unreachable_unreliable": false,
        })
    }

    fn fp() -> ArtifactFingerprint {
        ArtifactFingerprint {
            generated_head: "abc1234".into(),
            built_at: 1,
            fingerprint: "fp-test".into(),
        }
    }

    #[test]
    fn payload_carries_language_histograms_not_the_inventory() {
        let payload = build_preview_payload(&sample_map());
        // The inventory stays out: it is large and fully summarised by the
        // histograms derived from it.
        assert!(payload.get("files").is_none());
        assert!(payload.get("dependents").is_none());

        let subs = payload["subsystems"].as_array().unwrap();
        let cli = subs.iter().find(|s| s["area"] == "src/cli").unwrap();
        assert_eq!(cli["file_count"], 3);
        assert_eq!(cli["primary_language"], "python");
        assert_eq!(cli["languages"], json!([["python", 2], ["shell", 1]]));
    }

    #[test]
    fn every_bar_re_sums_to_the_total_beside_it() {
        // The 1486-vs-1503 bug: a capped ranking under-reports, and the page
        // draws the bar against a total it did not come from.
        let mut counts = BTreeMap::new();
        for i in 0..50 {
            counts.insert(format!("lang{i:02}"), i + 1);
        }
        let total: usize = counts.values().sum();
        let ranked = rank(&counts, REPO_LANG_CAP);
        assert_eq!(ranked.len(), REPO_LANG_CAP);
        assert_eq!(
            ranked.iter().map(|(_, n)| n).sum::<usize>(),
            total,
            "a capped ranking must fold its tail, not drop it"
        );
        assert!(ranked.iter().any(|(id, _)| id == "generic"));
    }

    #[test]
    fn a_file_lands_in_the_most_specific_subsystem() {
        let areas = vec!["vendor/g".to_string(), "vendor/g/inner".to_string()];
        let files = vec![
            json!({"path": "vendor/g/a.rs", "language": "rust"}),
            json!({"path": "vendor/g/inner/b.rs", "language": "rust"}),
            json!({"path": "elsewhere/c.rs", "language": "rust"}),
        ];
        let attribution = attribute_files_to_areas(&files, &areas);
        assert_eq!(attribution.by_area["vendor/g"]["rust"], 1);
        assert_eq!(attribution.by_area["vendor/g/inner"]["rust"], 1);
        assert_eq!(attribution.attributed, 2);
        // Repo totals count the unattributed file too, or the language bar
        // would describe only the covered slice.
        assert_eq!(attribution.repo_languages["rust"], 3);
    }

    #[test]
    fn coverage_reports_both_numbers() {
        let payload = build_preview_payload(&sample_map());
        let coverage = &payload["meta"]["coverage"];
        assert_eq!(coverage["indexed_total"], 5);
        assert_eq!(coverage["in_subsystems"], 4); // docs/ is not a subsystem
    }

    #[test]
    fn nodes_carry_official_linguist_colours() {
        let payload = build_preview_payload(&sample_map());
        let palette = &payload["meta"]["palette"];
        assert_eq!(palette["python"]["color"], "#3572A5");
        assert_eq!(palette["python"]["official"], true);
        assert_eq!(palette["rust"]["color"], "#dea584");
        assert_eq!(payload["meta"]["linguist_version"], LINGUIST_VERSION);

        let nodes = payload["nodes"].as_array().unwrap();
        let cli = nodes.iter().find(|n| n["area"] == "src/cli").unwrap();
        assert_eq!(cli["lang"], "python");
        assert_eq!(cli["entry"], true);
        assert_eq!(cli["boundary_hub"], false);
    }

    #[test]
    fn executable_entry_subsystems_and_library_boundary_hubs_emit_distinct_metadata() {
        let mut map = sample_map();
        map["subsystems"][1]["boundary_surfaces"] = json!([
            {
                "path": "crates/core/lib.rs",
                "cross_area_callers": 4,
                "public_symbols": 9,
            }
        ]);
        let payload = build_preview_payload(&map);
        assert_eq!(payload["meta"]["boundary_surfaces_computed"], true);

        let nodes = payload["nodes"].as_array().unwrap();
        let cli = nodes.iter().find(|n| n["area"] == "src/cli").unwrap();
        assert_eq!(cli["entry"], true);
        assert_eq!(cli["boundary_hub"], false);
        assert_eq!(cli["boundary_count"], 0);

        let core = nodes.iter().find(|n| n["area"] == "crates/core").unwrap();
        assert_eq!(core["entry"], false);
        assert_eq!(core["boundary_hub"], true);
        assert_eq!(core["boundary_count"], 1);

        let subs = payload["subsystems"].as_array().unwrap();
        let core_sub = subs.iter().find(|s| s["area"] == "crates/core").unwrap();
        assert_eq!(core_sub["boundary_hub"], true);
        assert_eq!(
            core_sub["boundary_surfaces"],
            json!([{
                "path": "crates/core/lib.rs",
                "cross_area_callers": 4,
                "public_symbols": 9,
            }])
        );
    }

    #[test]
    fn handoffs_and_neighbours_become_edges() {
        let payload = build_preview_payload(&sample_map());
        let links = payload["links"].as_array().unwrap();
        assert!(links.iter().any(|l| l["kind"] == "neighbor"));
        assert!(links
            .iter()
            .any(|l| l["kind"] == "handoff" && l["target"] == "crates/core"));
    }

    /// A sample map whose `src/cli` subsystem names `n` handoffs no drawn
    /// subsystem contains, so none of them can become an edge.
    fn map_with_unplaceable_handoffs(n: usize) -> Value {
        let mut map = sample_map();
        map["subsystems"][0]["handoff_paths"] = json!((0..n)
            .map(|i| format!("nowhere/{i}.py -> elsewhere/{i}.py"))
            .collect::<Vec<_>>());
        map
    }

    #[test]
    fn a_handoff_the_view_cannot_place_is_reported_not_dropped() {
        let payload = build_preview_payload(&map_with_unplaceable_handoffs(1));
        assert_eq!(payload["unresolved_handoffs_total"], 1);
        assert_eq!(
            payload["unresolved_handoffs"][0]["text"],
            "nowhere/0.py -> elsewhere/0.py"
        );
        assert_eq!(
            payload["unresolved_handoffs_by_subsystem"],
            json!({"src/cli": {"total": 1, "listed": 1}})
        );
        // And the page carries it: the embedded payload is what the script reads.
        let html = render_map_preview_html(&map_with_unplaceable_handoffs(1), &fp());
        assert!(html.contains("\"unresolved_handoffs_total\":1"));
        assert!(html.contains("unplaced"), "the page states the count");
    }

    #[test]
    fn the_unresolved_list_is_capped_but_its_true_total_is_not() {
        let payload = build_preview_payload(&map_with_unplaceable_handoffs(150));
        assert_eq!(
            payload["unresolved_handoffs"].as_array().unwrap().len(),
            UNRESOLVED_HANDOFF_CAP
        );
        assert_eq!(payload["unresolved_handoffs_total"], 150);
        assert_eq!(
            payload["unresolved_handoffs_by_subsystem"]["src/cli"],
            json!({"total": 150, "listed": UNRESOLVED_HANDOFF_CAP})
        );
    }

    #[test]
    fn a_map_with_every_handoff_placed_reports_zero_not_nothing() {
        let payload = build_preview_payload(&sample_map());
        assert_eq!(payload["unresolved_handoffs_total"], 0);
        assert_eq!(payload["unresolved_handoffs_by_subsystem"], json!({}));
    }

    /// The page reads only what the payload carries. The original port read a
    /// total no producer emitted, so a capped list read as the whole set.
    #[test]
    fn every_key_the_page_reads_is_one_the_payload_carries() {
        // Retargeted from the old inline script to the TypeScript that reads the
        // payload now. The repo-map page reaches it only through the named
        // `DATA` and `META` roots (`readPreview`), which is what the scan sees.
        let page = [
            include_str!("../assets/code-map/src/page/previewModel.ts"),
            include_str!("../assets/code-map/src/page/repoMapPage.ts"),
            include_str!("../assets/code-map/src/page/navigator.ts"),
        ]
        .join("\n");
        assert!(page.contains("META."), "the scan has something to scan");
        let payload = build_preview_payload(&map_with_unplaceable_handoffs(3));
        let missing = crate::viz::page_reads_missing_from(
            &page,
            &[("DATA", &payload), ("META", &payload["meta"])],
        );
        assert!(missing.is_empty(), "the page reads {missing:?}");
    }

    #[test]
    fn liveness_lists_are_capped() {
        let payload = build_preview_payload(&sample_map());
        assert_eq!(
            payload["liveness"]["unwired_candidates"]
                .as_array()
                .unwrap()
                .len(),
            LIVENESS_CAP
        );
    }

    #[test]
    fn liveness_projection_preserves_producer_totals_through_its_own_cap() {
        let mut map = sample_map();
        map["liveness_meta"] = json!({
            "unwired": {"shown": 400, "total": 900, "truncated": true},
            "entry_roots": {"shown": 1, "total": 1, "truncated": false}
        });
        let payload = build_preview_payload(&map);
        assert_eq!(
            payload["liveness"]["counts"]["unwired_candidates"],
            json!({
                "shown": 256, "available": 400, "total": 900, "truncated": true
            })
        );
        assert_eq!(
            payload["liveness"]["counts"]["entry_roots"],
            json!({
                "shown": 1, "available": 1, "total": 1, "truncated": false
            })
        );
    }

    #[test]
    fn legacy_and_contradictory_liveness_totals_remain_unknown() {
        for meta in [
            json!(null),
            json!({"unwired": {
                "shown": 400, "total": 2, "truncated": false
            }}),
            json!({"unwired": {
                "shown": 399, "total": 900, "truncated": true
            }}),
        ] {
            let mut map = sample_map();
            map["liveness_meta"] = meta;
            let payload = build_preview_payload(&map);
            assert_eq!(
                payload["liveness"]["counts"]["unwired_candidates"],
                json!({
                    "shown": 256, "available": 400, "total": null, "truncated": true
                })
            );
            assert_eq!(
                payload["liveness"]["counts"]["unreachable_files"],
                json!({
                    "shown": 0, "available": 0, "total": null, "truncated": null
                })
            );
        }
    }

    #[test]
    fn hostile_map_content_cannot_break_out_of_the_script() {
        let mut map = sample_map();
        map["subsystems"][0]["summary"] = json!("</script><script>alert(1)</script>");
        let html = render_map_preview_html(&map, &fp());
        assert!(!html.contains("</script><script>"));
        assert!(html.contains("\\u003c"));
        // The payload still round-trips: escaping must not corrupt the JSON.
        let parsed = crate::page::embedded_payload(&html);
        assert_eq!(
            parsed["subsystems"][0]["summary"],
            "</script><script>alert(1)</script>"
        );
    }

    #[test]
    fn a_hostile_area_name_renders_inert() {
        // Closes V1, now against the live renderer. The old stub interpolated
        // subsystem names straight into markup and relied on `html_escape` at
        // each sink. This renderer interpolates *no* map content into HTML at
        // all — every name reaches the page inside the escaped JSON and is put
        // in the DOM by `escapeHtml` client-side — so the guarantee is
        // structural, and this test pins that it stays that way.
        let hostile = "x<img src=x onerror=alert(1)>.ts";
        let mut map = sample_map();
        map["subsystems"][0]["area"] = json!(hostile);
        map["files"][0]["path"] = json!(hostile);
        let html = render_map_preview_html(&map, &fp());
        // The guarantee is that no *tag* forms. The attribute text itself
        // survives as characters inside a JSON string — harmless, and asserting
        // its absence would only pin an escaping scheme that does not need one.
        assert!(!html.contains("<img"), "no raw tag from map content");
        assert!(
            html.contains("\\u003cimg"),
            "the angle brackets are what must be escaped"
        );
        // It survives, escaped, in the payload — inert but not lost.
        let parsed = crate::page::embedded_payload(&html);
        assert_eq!(parsed["subsystems"][0]["area"], hostile);
    }

    #[test]
    fn page_is_offline_and_self_contained() {
        let html = render_map_preview_html(&sample_map(), &fp());
        assert!(html.contains("DevCouncil Repo Map"));
        // Rewritten from `contains("vasturiano/force-graph")`, which pinned the
        // old vendored renderer: the shared code-map page is the marker now.
        assert!(html.contains("devmap-code-map"), "shared renderer inlined");
        assert!(!html.contains("force-graph"), "the old renderer is retired");
        assert!(!html.contains("cdn.jsdelivr"));
        assert!(!html.contains("unpkg.com"));
        assert!(!html.contains("src=\"http"));
        assert!(html.contains("graph/graph.html"));
        assert!(html.contains("fingerprint:fp-test"));
        // One payload element and one mount point: nothing is substituted
        // twice, so no map content can be mistaken for either.
        assert_eq!(html.matches("id=\"devmap-payload\"").count(), 1);
        assert_eq!(html.matches("id=\"app\"").count(), 1);
    }

    #[test]
    fn an_empty_map_renders_without_claiming_coverage() {
        let payload = build_preview_payload(&json!({}));
        assert_eq!(payload["nodes"].as_array().unwrap().len(), 0);
        assert_eq!(payload["meta"]["coverage"]["indexed_total"], 0);
        assert_eq!(payload["meta"]["coverage"]["in_subsystems"], 0);
        let html = render_map_preview_html(&json!({}), &fp());
        assert!(html.contains("DevCouncil Repo Map"));
    }

    #[test]
    fn an_uncomputed_field_is_not_reported_as_empty() {
        // `handoff_paths: []` from a producer that never derived them must not
        // read as "nothing crosses a boundary".
        let stub = json!({
            "subsystems": [{"area": "a", "handoff_paths": [], "role_files": {}}],
        });
        let payload = build_preview_payload(&stub);
        assert_eq!(payload["meta"]["handoff_paths_computed"], false);
        assert_eq!(payload["meta"]["role_files_computed"], false);
        // And a map that demonstrably computed them says so.
        let payload = build_preview_payload(&sample_map());
        assert_eq!(payload["meta"]["handoff_paths_computed"], true);
        assert_eq!(payload["meta"]["role_files_computed"], true);
    }

    #[test]
    fn write_map_preview_reports_a_missing_map_rather_than_rendering_nothing() {
        let dir = std::env::temp_dir().join(format!("devmap-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("absent.json");
        let out = dir.join("map.html");
        let err = write_map_preview(&missing, &out).unwrap_err().to_string();
        assert!(err.contains("cannot read repo map"), "{err}");
        assert!(
            !out.exists(),
            "no page is written for a map that is not there"
        );

        let map_path = dir.join("repo_map.json");
        std::fs::write(&map_path, serde_json::to_string(&sample_map()).unwrap()).unwrap();
        let written = write_map_preview(&map_path, &out).unwrap();
        assert_eq!(written, out);
        assert!(std::fs::read_to_string(&out)
            .unwrap()
            .contains("DevCouncil Repo Map"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tiered_auxiliary_areas_surface_separately_and_resolve_cross_tier_handoffs() {
        let map = json!({
            "subsystems": [
                {
                    "area": "backend/contracts",
                    "summary": "contracts",
                    "neighbors": ["docs/devmap/design/probes/rust-type-paths"],
                    "handoff_paths": [
                        "backend/contracts/schema.py -> docs/devmap/design/probes/rust-type-paths/probe.py"
                    ],
                    "role_files": {}
                }
            ],
            "auxiliary_areas": [
                {
                    "area": "docs/devmap/design/probes/rust-type-paths",
                    "category": "probe",
                    "summary": "rust probe",
                    "neighbors": ["backend/contracts"],
                    "handoff_paths": [],
                    "role_files": {}
                }
            ],
            "files": [
                {"path": "backend/contracts/schema.py", "area": "backend/contracts", "language": "python", "kind": "code"},
                {"path": "docs/devmap/design/probes/rust-type-paths/probe.py", "area": "docs/devmap/design/probes/rust-type-paths", "language": "python", "kind": "code"}
            ],
            "meta": {"devmap_rust": {"auxiliary_areas_computed": true, "handoff_paths_computed": true}}
        });
        let payload = build_preview_payload(&map);
        assert_eq!(payload["subsystems"].as_array().unwrap().len(), 1);
        assert_eq!(payload["auxiliary_areas"].as_array().unwrap().len(), 1);
        assert_eq!(payload["auxiliary_areas"][0]["category"], "probe");
        assert_eq!(payload["meta"]["auxiliary_areas_computed"], true);
        assert_eq!(
            payload["unresolved_handoffs_total"], 0,
            "cross-tier handoff targeting an auxiliary area must resolve cleanly"
        );
        assert_eq!(payload["meta"]["coverage"]["in_subsystems"], 1);
    }
}
