//! Normalized architectural layer, subsystem, file-membership, and cross-subsystem
//! edge derivation and storage records.
//!
//! Used by both generation builds (`db/write.rs`) and incremental worktree delta
//! updates (`delta.rs`), and queried directly from normalized SQLite tables
//! without reading `generations.analysis_json`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use devmap_analyze::model::AnalysisSummary;
use devmap_extract::model::{Extraction, WiringKind};
use devmap_resolve::model::ResolutionResult;
use serde::{Deserialize, Serialize};

/// Maximum number of sample file-to-file handoff edges stored per subsystem pair.
pub const MAX_SAMPLE_SUBSYSTEM_EDGES: usize = 8;

/// Normalized row from `generation_layers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredLayer {
    pub layer_name: String,
    pub rank: i32,
    pub subsystem_count: u32,
    pub file_count: u32,
}

/// Normalized row from `generation_subsystems`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredSubsystem {
    pub subsystem_id: String,
    pub name: String,
    pub layer_name: String,
    pub parent_id: Option<String>,
    pub depth: u32,
    pub summary: String,
    pub cohesion_score: f32,
    pub file_count: u32,
    pub symbol_count: u32,
    pub entry_points: Vec<String>,
}

/// Normalized row from `generation_file_subsystems` joined with `paths`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFileSubsystem {
    pub file_path: String,
    pub subsystem_id: String,
    pub layer_name: String,
    pub is_entry_point: bool,
}

/// Normalized row from `generation_subsystem_edges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSubsystemEdge {
    pub source_subsystem: String,
    pub target_subsystem: String,
    pub edge_count: u32,
    pub sample_edges: Vec<String>,
}

/// Complete normalized architectural snapshot for a generation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoredArchitecture {
    pub generation_id: u32,
    pub layers: Vec<StoredLayer>,
    pub subsystems: Vec<StoredSubsystem>,
    pub files: Vec<StoredFileSubsystem>,
    pub edges: Vec<StoredSubsystemEdge>,
}

/// Canonical subsystem identifier for a repository-relative file path.
///
/// Uses the file's normalized parent directory (`/`-separated), or `"."` for
/// top-level files. Matches `devmap-query`'s `file_area` convention.
pub fn subsystem_id_for_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./").trim_start_matches('/');
    match trimmed.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() && parent != "." => parent.to_string(),
        _ => ".".to_string(),
    }
}

/// Immediate parent subsystem in the directory hierarchy, if any.
pub fn parent_subsystem_of(subsystem_id: &str) -> Option<String> {
    if subsystem_id == "." || subsystem_id.is_empty() {
        return None;
    }
    subsystem_id
        .rsplit_once('/')
        .map(|(parent, _)| parent.to_string())
        .filter(|parent| !parent.is_empty() && parent != ".")
}

/// Zero-based hierarchy depth of a subsystem identifier.
///
/// `"."` and single-segment areas (`"src"`, `"crates"`) have depth `0`;
/// `"src/auth"` has depth `1`; `"rust/devmap-store/src"` has depth `2`.
pub fn subsystem_depth(subsystem_id: &str) -> u32 {
    if subsystem_id == "." || subsystem_id.is_empty() {
        return 0;
    }
    subsystem_id.split('/').count().saturating_sub(1) as u32
}

/// Deterministic architectural layer name and ordering rank for a subsystem.
///
/// Lower rank sits closer to external entry points (UI/CLI/API); higher rank
/// sits closer to storage, infrastructure, or tests.
pub fn infer_layer(subsystem_id: &str, file_paths: &[&str]) -> (&'static str, i32) {
    let lower_area = format!("/{}/", subsystem_id.replace('\\', "/").to_ascii_lowercase());
    let has_seg = |needle: &str| lower_area.contains(needle);

    if has_seg("/test/")
        || has_seg("/tests/")
        || has_seg("/__tests__/")
        || has_seg("/spec/")
        || has_seg("/specs/")
        || has_seg("/testdata/")
        || has_seg("/fixtures/")
        || has_seg("/benchmarks/")
        || (!file_paths.is_empty() && file_paths.iter().all(|p| is_test_path(p)))
    {
        return ("tests", 6);
    }
    if has_seg("/ui/")
        || has_seg("/web/")
        || has_seg("/frontend/")
        || has_seg("/components/")
        || has_seg("/pages/")
        || has_seg("/views/")
        || has_seg("/app/")
    {
        return ("ui", 0);
    }
    if has_seg("/cli/")
        || has_seg("/cmd/")
        || has_seg("/commands/")
        || has_seg("/bin/")
        || lower_area.contains("-cli/")
    {
        return ("cli", 1);
    }
    if has_seg("/api/")
        || has_seg("/routes/")
        || has_seg("/handlers/")
        || has_seg("/controllers/")
        || has_seg("/endpoints/")
        || has_seg("/rpc/")
        || has_seg("/http/")
        || has_seg("/serve/")
        || has_seg("/server/")
        || lower_area.contains("-serve/")
    {
        return ("api", 2);
    }
    if has_seg("/service/")
        || has_seg("/services/")
        || has_seg("/query/")
        || has_seg("/engine/")
        || has_seg("/workflow/")
        || has_seg("/workflows/")
        || lower_area.contains("-query/")
    {
        return ("service", 3);
    }
    if has_seg("/store/")
        || has_seg("/storage/")
        || has_seg("/db/")
        || has_seg("/database/")
        || has_seg("/repo/")
        || has_seg("/repositories/")
        || has_seg("/models/")
        || has_seg("/schema/")
        || has_seg("/migrations/")
        || lower_area.contains("-store/")
    {
        return ("data", 4);
    }
    if has_seg("/infra/")
        || has_seg("/scripts/")
        || has_seg("/tools/")
        || has_seg("/config/")
        || has_seg("/deploy/")
        || has_seg("/ci/")
        || has_seg("/docs/")
        || has_seg("/vendor/")
    {
        return ("infra", 5);
    }
    if has_seg("/core/")
        || has_seg("/domain/")
        || has_seg("/lib/")
        || has_seg("/src/")
        || has_seg("/pkg/")
        || has_seg("/internal/")
        || has_seg("/extract/")
        || has_seg("/resolve/")
        || has_seg("/analyze/")
        || lower_area.contains("-extract/")
        || lower_area.contains("-resolve/")
        || lower_area.contains("-analyze/")
    {
        return ("core", 3);
    }
    ("other", 7)
}

/// Deterministic layer rank for a known layer name.
pub fn layer_rank(layer_name: &str) -> i32 {
    match layer_name {
        "ui" => 0,
        "cli" => 1,
        "api" => 2,
        "service" | "core" => 3,
        "data" => 4,
        "infra" => 5,
        "tests" => 6,
        _ => 7,
    }
}

fn is_test_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    lower.contains("/test/")
        || lower.contains("/tests/")
        || lower.contains("__tests__")
        || lower.ends_with("_test.rs")
        || lower.ends_with("_test.go")
        || lower.ends_with("_test.py")
        || lower.ends_with(".test.ts")
        || lower.ends_with(".test.tsx")
        || lower.ends_with(".test.js")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".spec.js")
        || Path::new(&lower)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("test_"))
}

/// Whether wiring evidence marks this extraction as an entry point.
pub fn is_entry_point_extraction(ext: &Extraction) -> bool {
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

/// Resolve a relative import specifier (e.g. `../store/db` or `./util`) against
/// `source_file` into a normalized repo-relative target path candidate.
pub fn resolve_relative_import_path(source_file: &str, specifier: &str) -> Option<String> {
    let spec = specifier.trim();
    if !(spec.starts_with("./") || spec.starts_with("../")) {
        return None;
    }
    let normalized_source = source_file.replace('\\', "/");
    let mut parts: Vec<&str> = match normalized_source.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() && dir != "." => dir.split('/').collect(),
        _ => Vec::new(),
    };
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Build a concise deterministic summary for a subsystem.
pub fn build_subsystem_summary(
    subsystem_id: &str,
    layer_name: &str,
    file_count: u32,
    symbol_count: u32,
    entry_points: &[String],
) -> String {
    if entry_points.is_empty() {
        format!(
            "{layer_name} subsystem `{subsystem_id}` ({file_count} files, {symbol_count} symbols)"
        )
    } else {
        format!(
            "{layer_name} subsystem `{subsystem_id}` ({file_count} files, {symbol_count} symbols, {} entry points)",
            entry_points.len()
        )
    }
}

/// Derive all normalized architecture table rows for a generation from its
/// extractions, resolved edges, and community analysis.
pub fn derive_generation_architecture(
    generation_id: u32,
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    analysis: &AnalysisSummary,
) -> StoredArchitecture {
    // Map file_path -> (subsystem_id, symbol_count, is_entry_point)
    let mut sub_files: BTreeMap<String, Vec<&Extraction>> = BTreeMap::new();
    let mut file_to_subsystem: BTreeMap<String, String> = BTreeMap::new();
    for ext in extractions {
        let sub_id = subsystem_id_for_path(&ext.file_path);
        file_to_subsystem.insert(ext.file_path.clone(), sub_id.clone());
        sub_files.entry(sub_id).or_default().push(ext);
    }

    // Best community cohesion per subsystem from analysis.communities (without
    // relying on analysis_json at query time).
    let mut sub_cohesion: BTreeMap<String, (f32, usize)> = BTreeMap::new();
    for comm in &analysis.communities {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for member in &comm.members {
            let sub_id = subsystem_id_for_path(member);
            *counts.entry(sub_id).or_default() += 1;
        }
        for (sub_id, member_count) in counts {
            let entry = sub_cohesion.entry(sub_id).or_insert((0.0, 0));
            if member_count > entry.1 {
                *entry = (comm.cohesion_score, member_count);
            }
        }
    }

    let mut subsystems = Vec::with_capacity(sub_files.len());
    let mut files = Vec::with_capacity(extractions.len());
    let mut layer_acc: BTreeMap<String, (i32, u32, u32)> = BTreeMap::new();

    for (sub_id, exts) in &sub_files {
        let mut paths: Vec<&str> = exts.iter().map(|e| e.file_path.as_str()).collect();
        paths.sort_unstable();
        let (layer_name, rank) = infer_layer(sub_id, &paths);
        let parent_id = parent_subsystem_of(sub_id);
        let depth = subsystem_depth(sub_id);
        let mut entry_points: Vec<String> = exts
            .iter()
            .filter(|e| is_entry_point_extraction(e))
            .map(|e| e.file_path.clone())
            .collect();
        entry_points.sort();
        entry_points.dedup();
        let symbol_count: u32 = exts
            .iter()
            .map(|e| e.symbols.len() as u32)
            .fold(0u32, u32::saturating_add);
        let file_count = exts.len() as u32;
        let cohesion_score = sub_cohesion
            .get(sub_id)
            .map(|(score, _)| *score)
            .unwrap_or(0.0);
        let summary =
            build_subsystem_summary(sub_id, layer_name, file_count, symbol_count, &entry_points);

        for ext in exts {
            files.push(StoredFileSubsystem {
                file_path: ext.file_path.clone(),
                subsystem_id: sub_id.clone(),
                layer_name: layer_name.to_string(),
                is_entry_point: is_entry_point_extraction(ext),
            });
        }

        let layer_entry = layer_acc
            .entry(layer_name.to_string())
            .or_insert((rank, 0, 0));
        layer_entry.1 = layer_entry.1.saturating_add(1);
        layer_entry.2 = layer_entry.2.saturating_add(file_count);

        subsystems.push(StoredSubsystem {
            subsystem_id: sub_id.clone(),
            name: sub_id.clone(),
            layer_name: layer_name.to_string(),
            parent_id,
            depth,
            summary,
            cohesion_score,
            file_count,
            symbol_count,
            entry_points,
        });
    }

    files.sort_by(|a, b| a.file_path.cmp(&b.file_path));

    let mut layers: Vec<StoredLayer> = layer_acc
        .into_iter()
        .map(
            |(layer_name, (rank, subsystem_count, file_count))| StoredLayer {
                layer_name,
                rank,
                subsystem_count,
                file_count,
            },
        )
        .collect();
    layers.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| a.layer_name.cmp(&b.layer_name))
    });

    // Cross-subsystem edges from resolved edges.
    let mut edge_counts: BTreeMap<(String, String), (u32, BTreeSet<String>)> = BTreeMap::new();
    for edge in &resolution.edges {
        let Some(src_sub) = file_to_subsystem.get(&edge.source_file) else {
            continue;
        };
        let Some(dst_sub) = file_to_subsystem.get(&edge.target_file) else {
            continue;
        };
        if src_sub == dst_sub {
            continue;
        }
        let entry = edge_counts
            .entry((src_sub.clone(), dst_sub.clone()))
            .or_insert_with(|| (0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(1);
        if entry.1.len() < MAX_SAMPLE_SUBSYSTEM_EDGES {
            entry
                .1
                .insert(format!("{} -> {}", edge.source_file, edge.target_file));
        }
    }

    let edges: Vec<StoredSubsystemEdge> = edge_counts
        .into_iter()
        .map(
            |((source_subsystem, target_subsystem), (edge_count, samples))| StoredSubsystemEdge {
                source_subsystem,
                target_subsystem,
                edge_count,
                sample_edges: samples.into_iter().collect(),
            },
        )
        .collect();

    StoredArchitecture {
        generation_id,
        layers,
        subsystems,
        files,
        edges,
    }
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use crate::delta::{DeltaEdgeRecord, DeltaStore};
    use crate::Store;
    use devmap_analyze::analyze;
    use devmap_extract::extract_file;
    use devmap_resolve::Resolver;

    #[test]
    fn fresh_v36_and_migrated_v35_stores_persist_architecture_tables() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-arch-v36-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let extractions = vec![
            extract_file(
                "api/handler.ts",
                "import { query } from '../store/db';\nexport function handle() {\n  return query();\n}\n",
            ),
            extract_file(
                "store/db.ts",
                "export function query() {\n  return 1;\n}\n",
            ),
        ];
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).expect("resolve");
        let analysis = analyze(&extractions, &resolution);

        // 1. Fresh v36 store
        let fresh_path = dir.join("fresh.sqlite");
        let fresh = Store::open(&fresh_path).expect("open fresh v36 store");
        let gen_id = fresh
            .save_generation(&extractions, &resolution, &analysis)
            .expect("save generation");
        let arch = fresh
            .latest_architecture()
            .expect("read arch")
            .expect("some arch");
        assert_eq!(arch.generation_id, gen_id);
        assert_eq!(arch.layers.len(), 2);
        assert_eq!(arch.subsystems.len(), 2);
        assert_eq!(arch.files.len(), 2);
        assert_eq!(arch.edges.len(), 1);
        assert_eq!(arch.edges[0].source_subsystem, "api");
        assert_eq!(arch.edges[0].target_subsystem, "store");
        assert!(arch.edges[0].edge_count >= 1);

        // 2. Simulate a v35 store (drop v36 tables + stamp user_version = 35),
        //    then reopen to migrate v35 -> v36 and verify schema & writes.
        let v30_path = dir.join("migrated.sqlite");
        {
            let seed = Store::open(&v30_path).expect("seed");
            drop(seed);
            let conn = rusqlite::Connection::open(&v30_path).unwrap();
            conn.execute_batch(
                "DROP TABLE generation_layers;
                 DROP TABLE generation_subsystems;
                 DROP TABLE generation_file_subsystems;
                 DROP TABLE generation_subsystem_edges;
                 PRAGMA user_version = 35;",
            )
            .unwrap();
        }
        let migrated = Store::open(&v30_path).expect("migrate v35 to v36");
        migrated
            .save_generation(&extractions, &resolution, &analysis)
            .expect("save after migration");
        let mig_arch = migrated
            .latest_architecture()
            .expect("read migrated arch")
            .expect("some migrated arch");
        assert_eq!(mig_arch.subsystems.len(), 2);
        assert_eq!(mig_arch.edges.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delta_architecture_upsert_tombstone_and_legacy_readonly_compat() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-delta-arch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Fresh delta persists file subsystem and cross-subsystem import edge.
        let delta_path = dir.join("delta.sqlite");
        let delta = DeltaStore::open(&delta_path).expect("open delta");
        let ext = extract_file(
            "api/routes.py",
            "def get_user():\n    return 1\n\nif __name__ == '__main__':\n    get_user()\n",
        );
        let edges = vec![DeltaEdgeRecord {
            path: "api/routes.py".to_string(),
            source_symbol: "api/routes.py".to_string(),
            target_symbol: "../store/users.py".to_string(),
            edge_kind: "Imports".to_string(),
            confidence: 95,
        }];
        delta
            .upsert_extracted_file("api/routes.py", "hash1", &ext, &edges, 1000)
            .expect("upsert");

        let overrides = delta.load_architecture_overrides().expect("load overrides");
        assert_eq!(overrides.file_subsystems.len(), 1);
        assert_eq!(overrides.file_subsystems[0].subsystem_id, "api");
        assert_eq!(overrides.file_subsystems[0].layer_name, "api");
        assert!(overrides.file_subsystems[0].is_entry_point);
        assert_eq!(overrides.subsystem_edges.len(), 1);
        assert_eq!(overrides.subsystem_edges[0].source_subsystem, "api");
        assert_eq!(overrides.subsystem_edges[0].target_subsystem, "store");

        // Tombstoning cascades away file_subsystems and subsystem_edges.
        delta
            .tombstone_file("api/routes.py", "TOMBSTONE", 2000)
            .expect("tombstone");
        let after_tombstone = delta.load_architecture_overrides().expect("load overrides");
        assert!(after_tombstone.file_subsystems.is_empty());
        assert!(after_tombstone.subsystem_edges.is_empty());
        assert_eq!(after_tombstone.tombstoned_paths, vec!["api/routes.py"]);

        // 2. Legacy 3-table delta.sqlite opens read-only and returns empty arch overrides.
        let legacy_path = dir.join("legacy.sqlite");
        {
            let conn = rusqlite::Connection::open(&legacy_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE delta_files (path TEXT PRIMARY KEY, content_hash TEXT NOT NULL, tombstoned INTEGER NOT NULL, extraction_json TEXT, updated_at_ms INTEGER NOT NULL);
                 CREATE TABLE delta_symbols (path TEXT NOT NULL, qualified_name TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, span_start INTEGER NOT NULL, span_end INTEGER NOT NULL, is_exported INTEGER NOT NULL, content_hash INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (path, qualified_name));
                 CREATE TABLE delta_edges (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL, source_symbol TEXT NOT NULL, target_symbol TEXT NOT NULL, edge_kind TEXT NOT NULL, confidence INTEGER NOT NULL);",
            )
            .unwrap();
        }
        let legacy = DeltaStore::open_read_only(&legacy_path)
            .expect("open legacy read-only")
            .expect("some legacy delta");
        let legacy_overrides = legacy
            .load_architecture_overrides()
            .expect("legacy overrides");
        assert!(legacy_overrides.file_subsystems.is_empty());
        assert!(legacy_overrides.subsystem_edges.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
