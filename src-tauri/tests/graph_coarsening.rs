//! Integration tests for the `research-graph-coarsening` prototype.
//!
//! Exercises DevMap subsystem resolution, cached cold/warm git metadata extraction,
//! pure topological vs module-aware multi-level hierarchies, steerable open/close
//! cuts, subsystem drill-down, and formal GrouseFlocks DAG/edge-conservation invariants.

use std::path::Path;
use waylode_lib::devmap::repo_map::{RepoMapDocument, RepoMapSubsystem};
use waylode_lib::graph::coarsening::{
    build_hierarchy_if_enabled, is_research_coarsening_enabled, CoarseningHierarchy,
    CoarseningMode, CommitFileMeta, CommitMetadataCache, ModuleResolver,
    RESEARCH_GRAPH_COARSENING_ENV,
};
use waylode_lib::graph::{LaneSolver, MainlineHint, RawCommitNode};
use waylode_lib::procguard::LockedSpawn;

fn commit(id: &str, parents: &[&str], ts: i64, author: &str) -> RawCommitNode {
    RawCommitNode {
        id: id.to_string(),
        parent_ids: parents.iter().map(|s| s.to_string()).collect(),
        timestamp: ts,
        author_name: author.to_string(),
        author_email: format!("{author}@example.com"),
        summary: format!("commit {id}"),
    }
}

fn meta(id: &str, paths: &[&str], resolver: &ModuleResolver) -> CommitFileMeta {
    let owned: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
    CommitFileMeta::from_paths(id.to_string(), &owned, resolver)
}

#[test]
fn devmap_longest_prefix_and_directory_fallback() {
    let doc = RepoMapDocument {
        subsystems: vec![
            RepoMapSubsystem {
                area: "src-tauri/src".to_string(),
                ..Default::default()
            },
            RepoMapSubsystem {
                area: "src-tauri/src/graph".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let resolver = ModuleResolver::from_repo_map(Some(&doc));
    assert_eq!(
        resolver.resolve_path("src-tauri/src/graph/lane_solver.rs"),
        "src-tauri/src/graph"
    );
    assert_eq!(
        resolver.resolve_path("src-tauri/src/commands/commit_graph.rs"),
        "src-tauri/src"
    );
    assert_eq!(
        resolver.resolve_path("src/lib/canvas/GraphRenderer.ts"),
        "src/lib/canvas"
    );
    assert_eq!(resolver.resolve_path("README.md"), "<root>");
}

#[test]
fn linear_stem_splits_by_module_and_preserves_high_coherence() {
    let resolver = ModuleResolver::new();
    let commits = vec![
        commit("c6", &["c5"], 600, "agent-a"),
        commit("c5", &["c4"], 500, "agent-a"),
        commit("c4", &["c3"], 400, "agent-a"),
        commit("c3", &["c2"], 300, "agent-b"),
        commit("c2", &["c1"], 200, "agent-b"),
        commit("c1", &[], 100, "agent-b"),
    ];
    let metas = vec![
        meta("c6", &["src-tauri/src/graph/a.rs"], &resolver),
        meta("c5", &["src-tauri/src/graph/b.rs"], &resolver),
        meta("c4", &["src-tauri/src/graph/c.rs"], &resolver),
        meta("c3", &["src/lib/canvas/x.ts"], &resolver),
        meta("c2", &["src/lib/canvas/y.ts"], &resolver),
        meta("c1", &["src/lib/canvas/z.ts"], &resolver),
    ];

    let topo = CoarseningHierarchy::build(&commits, Some(&metas), CoarseningMode::PureTopological);
    let mod_aware = CoarseningHierarchy::build(
        &commits,
        Some(&metas),
        CoarseningMode::module_aware_default(),
    );

    let topo_l1 = topo.cut_at_level(1);
    topo.verify_invariants(&topo_l1).expect("topo L1 valid");
    assert_eq!(topo_l1.active.len(), 1);
    assert!((topo.project(&topo_l1).nodes[0].coherence - 0.5).abs() < 1e-9);

    let mod_l1 = mod_aware.cut_at_level(1);
    mod_aware.verify_invariants(&mod_l1).expect("mod L1 valid");
    assert_eq!(mod_l1.active.len(), 2);
    let mod_proj = mod_aware.project(&mod_l1);
    assert_eq!(mod_proj.nodes[0].dominant_module, "src-tauri/src/graph");
    assert_eq!(mod_proj.nodes[1].dominant_module, "src/lib/canvas");
    assert!((mod_proj.nodes[0].coherence - 1.0).abs() < 1e-9);
    assert!((mod_proj.nodes[1].coherence - 1.0).abs() < 1e-9);
}

#[test]
fn multi_agent_subsystem_drilldown_and_steerable_roundtrip() {
    let resolver = ModuleResolver::new();
    let commits = vec![
        commit("m2", &["m1", "f2"], 700, "agent-canvas"),
        commit("f2", &["f1"], 650, "agent-canvas"),
        commit("f1", &["m1"], 600, "agent-canvas"),
        commit("m1", &["root", "g2"], 500, "agent-graph"),
        commit("g2", &["g1"], 450, "agent-graph"),
        commit("g1", &["root"], 400, "agent-graph"),
        commit("root", &[], 100, "maintainer"),
    ];
    let metas = vec![
        meta("m2", &["src/lib/canvas/merge.ts"], &resolver),
        meta("f2", &["src/lib/canvas/render.ts"], &resolver),
        meta("f1", &["src/lib/canvas/layout.ts"], &resolver),
        meta("m1", &["src-tauri/src/graph/merge.rs"], &resolver),
        meta("g2", &["src-tauri/src/graph/solver.rs"], &resolver),
        meta("g1", &["src-tauri/src/graph/mod.rs"], &resolver),
        meta("root", &["README.md"], &resolver),
    ];

    let h = CoarseningHierarchy::build(
        &commits,
        Some(&metas),
        CoarseningMode::module_aware_default(),
    );
    let mut flat_solver = LaneSolver::new(12);
    let flat_rows = flat_solver.solve_with_mainline(&commits, &MainlineHint::default());

    for level in 0..=3 {
        let cut = h.cut_at_level(level);
        h.verify_invariants(&cut)
            .unwrap_or_else(|e| panic!("level {level} failed: {e}"));
        let metrics = h.compute_metrics(&cut, &flat_rows, &MainlineHint::default());
        assert_eq!(metrics.original_nodes, commits.len());
        assert!(metrics.weighted_file_coherence >= 0.75);
    }

    let mut cut = h.cut_at_level(2);
    assert_eq!(cut.active.len(), 3);

    // Drill into `src-tauri/src/graph` only; `src/lib/canvas` stays folded.
    let opened = h.expand_subsystem(&mut cut, "src-tauri/src/graph");
    assert!(opened >= 1);
    h.verify_invariants(&cut)
        .expect("post-drilldown invariants");

    let proj = h.project(&cut);
    assert!(proj
        .nodes
        .iter()
        .any(|n| n.dominant_module == "src/lib/canvas" && n.commit_count == 3));
    let graph_leaves = proj
        .nodes
        .iter()
        .filter(|n| n.dominant_module == "src-tauri/src/graph" && n.commit_count == 1)
        .count();
    assert_eq!(graph_leaves, 3);

    let graph_bubble = h.level_cuts[2]
        .iter()
        .copied()
        .find(|&id| h.metanodes[id].dominant_module == "src-tauri/src/graph")
        .expect("graph bubble exists");
    h.close_metanode(&mut cut, graph_bubble)
        .expect("close graph bubble");
    assert_eq!(cut.active.len(), 3);
    h.verify_invariants(&cut).expect("post-close invariants");
}

#[test]
fn non_convex_external_edge_never_introduces_cycle() {
    let commits = vec![
        commit("top", &["ext", "m"], 900, "dev"),
        commit("ext", &["b1"], 800, "dev"),
        commit("m", &["p0", "b2"], 700, "dev"),
        commit("b2", &["b1"], 600, "dev"),
        commit("b1", &["root"], 500, "dev"),
        commit("p0", &["root"], 400, "dev"),
        commit("root", &[], 100, "dev"),
    ];
    for mode in [
        CoarseningMode::PureTopological,
        CoarseningMode::module_aware_default(),
    ] {
        let h = CoarseningHierarchy::build(&commits, None, mode);
        for level in 0..=3 {
            let cut = h.cut_at_level(level);
            h.verify_invariants(&cut)
                .unwrap_or_else(|e| panic!("mode {mode:?} level {level} failed: {e}"));
        }
    }
}

#[test]
fn runtime_env_gate_returns_none_when_unset() {
    if std::env::var(RESEARCH_GRAPH_COARSENING_ENV).is_err() {
        assert!(!is_research_coarsening_enabled());
        let commits = vec![
            commit("c2", &["c1"], 200, "dev"),
            commit("c1", &[], 100, "dev"),
        ];
        assert!(
            build_hierarchy_if_enabled(&commits, None, CoarseningMode::module_aware_default())
                .is_none()
        );
    }
}

#[test]
fn metadata_cache_cold_then_warm_on_current_repo() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    if !repo_root.join(".git").exists() {
        return;
    }
    let out = std::process::Command::new("git")
        .current_dir(repo_root)
        .args([
            "log",
            "--topo-order",
            "-n32",
            "--format=format:%H%x01%P%x01%ct%x01%an%x01%ae%x01%s%x00",
        ])
        .output_locked()
        .expect("git log");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let commits: Vec<RawCommitNode> = stdout
        .split('\0')
        .filter_map(|r| {
            let r = r.trim_matches('\n');
            if r.is_empty() {
                return None;
            }
            let mut f = r.splitn(6, '\x01');
            let id = f.next()?.trim().to_string();
            let parents: Vec<String> = f
                .next()
                .unwrap_or("")
                .split_whitespace()
                .map(String::from)
                .collect();
            Some(RawCommitNode {
                id,
                parent_ids: parents,
                timestamp: f.next().unwrap_or("0").parse().unwrap_or(0),
                author_name: f.next().unwrap_or("").to_string(),
                author_email: f.next().unwrap_or("").to_string(),
                summary: f.next().unwrap_or("").to_string(),
            })
        })
        .collect();
    assert!(!commits.is_empty());

    let resolver = ModuleResolver::new();
    let mut cache = CommitMetadataCache::new();
    let (cold_metas, cold_stats) = cache
        .extract_for_commits(repo_root, &commits, &resolver)
        .expect("cold extract");
    assert_eq!(cold_metas.len(), commits.len());
    assert_eq!(cold_stats.cache_hits, 0);
    assert!(cold_stats.cold_fetched > 0);

    let (warm_metas, warm_stats) = cache
        .extract_for_commits(repo_root, &commits, &resolver)
        .expect("warm extract");
    assert_eq!(warm_metas.len(), commits.len());
    assert_eq!(warm_stats.cache_hits, commits.len());
    assert_eq!(warm_stats.cold_fetched, 0);
}
