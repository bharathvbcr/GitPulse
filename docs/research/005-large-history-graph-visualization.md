# Research Report 005: Large History Graph Visualization via DevMap Module-Aware Hierarchical Commit Clustering

**Status:** Prototype evaluated  
**Recommendation:** **`iterate`**  
**Feature Gate:** Cargo feature `research-graph-coarsening` + runtime env var `WAYLODE_RESEARCH_GRAPH_COARSENING=1`  
**Date:** 2026-12-16  
**Prototype Code:** `src-tauri/src/graph/coarsening.rs`, `src-tauri/tests/graph_coarsening.rs`, `src-tauri/benches/graph_coarsening.rs`

---

## 1. Executive Summary & Recommendation

We prototyped and benchmarked a multi-level, topology-preserving, DevMap/directory module-aware commit-graph coarsening engine (`CoarseningHierarchy`) against both the shipped flat `LaneSolver` baseline (`src-tauri/src/graph/lane_solver.rs`) and a pure topological coarsening baseline across three real multi-agent repositories: **GitPulse** (5,000-commit window, 820 merges), **Manvi** (3,329 commits, 996 merges), and **DevCouncil** (5,000-commit window, 1,691 merges).

### Recommendation: **`iterate`**

Per the refutation gate, we **do not adopt** the v1 prototype into default builds yet, and we **do not drop** the direction:

1. **Why not `adopt` yet (refutation gate triggers):**
   - **Cold metadata indexing crosses the 500 ms / 5,000-commit ceiling on GitPulse:** Batched `git log --no-walk=unsorted --stdin --no-renames --name-only` measured **512.29 ms p50** (p95 **527.34 ms**, IQR **17.49 ms** / 3.4%) on GitPulse's 5,000-commit window (Manvi: **356.95 ms / 5k**; DevCouncil: **367.16 ms / 5k**). While warm cache hits drop to **3.43–8.31 ms**, a synchronous cold load would visibly stall initial graph paint on GitPulse.
   - **Module-aware L3 misses the >= 65% visible node reduction target:** Strict fine-grained module clustering reduced visible nodes by **45.8%** (GitPulse), **43.4%** (Manvi), and **55.9%** (DevCouncil), whereas pure topological coarsening achieved **94.0%–98.0%** reduction at half the hierarchy build time (**38.91–62.29 ms** vs **108.60–134.31 ms**).
   - **DevCouncil still exceeds the 4,096 px canvas ceiling:** Peak lanes fell 47.1% (329 -> 174 lanes; 9,870 px -> 5,220 px at 30 px/lane), which still clips 1,124 px past `MAX_GRAPH_CONTENT_WIDTH` (`src/lib/graph/graphLayout.ts:L17`). Manvi *does* fit under 4,096 px after coarsening (195 -> 116 lanes; 5,850 px -> 3,480 px).
2. **Why not `drop` (strong positive signal):**
   - **Pure topological coarsening destroys subsystem coherence:** Its post-hoc file-locality coherence collapses to **0.270–0.426** across all three repositories, confirming that pure topological folding merges unrelated subsystems and cannot answer *"which cluster touched `src-tauri/src/graph/` vs `src/lib/canvas/`"*. Module-aware clustering lifts multi-commit cluster file-locality coherence to **0.818–0.896** (commit-majority coherence **0.848–0.919**), clearing both the **0.60** refutation floor and the **0.75** target on clusters.
   - **Steerable drill-down is fast and formally sound:** Full interactive `open_metanode` and `close_metanode` round-trips (cut mutation + quotient DAG projection + `LaneSolver` layout) complete in **8.57–24.89 ms p50** (all well under the **50 ms** median target), with **100% verified** partition completeness, strict DAG acyclicity, and exact inter-metanode edge-multiplicity conservation across all 13,329 real commits.

---

## 2. Problem Statement & Literature Grounding

Waylode's current commit-graph pipeline (`src-tauri/src/commands/commit_graph.rs`, `src-tauri/src/graph/lane_solver.rs:L42-L64`) emits flat 1:1 `VisualCommitRow` lists with no supernodes, folding, or subsystem labels. On dense multi-agent histories, `src/lib/graph/graphLayout.ts:L17-L63` caps `MAX_GRAPH_CONTENT_WIDTH` at **4,096 px** (~136 lanes at 30 px) and balanced mode at **440 px** (~14 lanes), clipping wide histories off canvas:
- **Manvi** peaks at **195 lanes (5,850 px)** — clipping **59 columns** past 4,096 px.
- **DevCouncil** peaks at **329 lanes (9,870 px)** — clipping **193 columns** past 4,096 px.

The prototype combines four published techniques:
- **TopoLayout** (Archambault, Munzner, and Auber, *IEEE TVCG* 13(2):305–317, 2007, DOI `10.1109/TVCG.2007.46`): topological feature decomposition (linear stems and closed biconnected hammocks).
- **GrouseFlocks** (Archambault, Munzner, and Auber, *IEEE TVCG* 14(4):900–913, 2008, DOI `10.1109/TVCG.2008.34`): steerable attribute-driven metanode hierarchies with edge and connectivity conservation across arbitrary open/close cuts.
- **Hierarchical Aggregation** (Elmqvist and Fekete, *IEEE TVCG* 16(3):439–454, 2010, DOI `10.1109/TVCG.2009.84`): multiscale semantic zoom with drill-down interactions.
- **Githru** (Kim et al., *IEEE TVCG* 27(2):656–666, 2021, DOI `10.1109/TVCG.2020.3030414`): stem reconstruction, Context-Preserving Squash Merge (CSM), and file-attribute commit clustering.

---

## 3. Prototype Architecture & Formal Invariants

All prototype code lives in `src-tauri/src/graph/coarsening.rs`, gated at compile time by Cargo feature `research-graph-coarsening` (off by default) and at runtime by `WAYLODE_RESEARCH_GRAPH_COARSENING=1`. Default builds compile zero prototype code.

### Multi-Level Hierarchy (`CoarseningHierarchy`, Levels `0..=3`)
- **Level 0 (`Leaf`):** Individual commits (`RawCommitNode`).
- **Level 1 (`LinearStem` / `ModuleRun`):** Maximal single-parent, single-child chains. In `ModuleAware` mode, runs split whenever the dominant DevMap subsystem / directory signature changes or combined file-locality coherence drops below `min_coherence` (`0.75`).
- **Level 2 (`MergeBubble`):** Githru CSM closed feature-branch hammocks. For each merge node `m`, probes merged-in side branches `B` where every incoming edge to `B` originates inside `B ∪ {m}` (strict convexity), collapsing `{m} ∪ B` (or `B` alone if `m` belongs to a different module) when coherence permits.
- **Level 3 (`SubsystemPhase`):** Coarsest semantic zoom. Contracts compatible **cover edges** `(u -> v)` — edges verified via BFS to have no alternate directed path from `u` to `v` of length >= 2 — while keeping combined file-locality coherence >= `0.75` (in `ModuleAware` mode) or up to 64 commits/phase (in `PureTopological` mode).

### Verified Invariants
Because every level is built exclusively from acyclicity-preserving contractions (linear paths, closed convex bubbles, and verified cover edges), **every steerable cut** (`cut_at_level`, `open_metanode`, `close_metanode`, `expand_subsystem`) is guaranteed to satisfy:
1. **Partition completeness & disjointness:** Every leaf commit belongs to exactly one active metanode.
2. **Temporal / topological order preservation:** Every projected quotient edge `(u -> v)` satisfies `pos(u) < pos(v)` (strict DAG, zero cycles), tie-broken by earliest leaf row index.
3. **Exact edge-multiplicity conservation:** The sum of inter-metanode edge weights equals the exact number of original leaf DAG edges crossing active metanode boundaries.

`CoarseningHierarchy::verify_invariants` asserted all three invariants across every level (`0..=3`) of both modes and post-open/close cuts on all 13,329 real commits in the benchmark suite with zero violations.

### Module Resolution & Metadata Caching
- `ModuleResolver::from_repo_map(Option<&RepoMapDocument>)` performs longest-prefix matching against DevMap `RepoMapDocument::subsystems` areas, falling back to deterministic multi-segment directory signatures (`src-tauri/src/<mod>`, `src/lib/<mod>`, `crates/<crate>`, `backend/<mod>`, `manvi/<mod>`, etc.) when no DevMap manifest is present.
- `CommitMetadataCache` extracts per-commit changed paths in a single batched `git -c core.quotepath=off log --no-walk=unsorted --stdin --no-renames --name-only --format=format:%x1e%H` invocation for uncached OIDs only. Merge commits with zero direct `--name-only` paths inherit module counts from their merged-in parents bottom-up in memory (avoiding expensive `--diff-merges` git tree diffs, which added +395 ms on DevCouncil in pre-probes).

---

## 4. Experimental Setup & Noise Floors

- **Host:** Linux `x86_64` (kernel 6.18.65), 4-core Intel Xeon @ 2.30 GHz.
- **Build:** `opt-level = 3` (`cargo bench --no-default-features --features research-graph-coarsening --bench graph_coarsening` with `CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`).
- **Sampling:** `n = 12` repeated timed runs per case (`warmup = 2` for in-memory operations; `warmup = 1` with `cache.clear()` before every cold metadata sample).
- **Noise floor:** Reported explicitly as **IQR** (`p75 - p25`) and relative noise floor **`IQR / p50`** (`1.1%–8.6%` across core timings).
- **Corpora:** Up to `DEFAULT_MAX_COMMITS = 5,000` newest commits in `--all --topo-order`:
  - **GitPulse:** 5,000 commits (820 merges, 16.4% merge ratio), 53 refs.
  - **Manvi:** 3,329 commits (996 merges, 29.9% merge ratio), 74 refs.
  - **DevCouncil:** 5,000 commits (1,691 merges, 33.8% merge ratio), 397 refs.

---

## 5. Benchmark Results

### 5.1 Cold vs. Warm Per-Commit Metadata Extraction

| Repository | Commits | Cold p50 (ms) | Cold p95 (ms) | Cold IQR / Noise | Cold Norm / 5k (ms) | Warm p50 (ms) | Warm p95 (ms) | Cache RAM |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **GitPulse** | 5,000 | **512.29** | 527.34 | 17.49 ms (3.4%) | **512.29** *(> 500 ms gate)* | 8.31 | 8.91 | 1.87 MB |
| **Manvi** | 3,329 | **237.66** | 255.54 | 8.47 ms (3.6%) | **356.95** | 3.43 | 3.56 | 1.15 MB |
| **DevCouncil** | 5,000 | **367.16** | 374.83 | 12.39 ms (3.4%) | **367.16** | 6.55 | 7.23 | 1.62 MB |

- Caching cuts repeat extraction latency by **98.2%–98.6%** (from 238–512 ms down to 3.4–8.3 ms) at a modest **1.15–1.87 MB** memory cost.
- However, **GitPulse's cold extraction (512.29 ms p50, 527.34 ms p95)** breaches the **500 ms per 5,000 commits** refutation gate due to larger commit trees in GitPulse's working history.

### 5.2 Compression, Lane Width & Coherence: Flat vs. Pure Topological vs. Module-Aware (L3)

Width is computed at `30 px / lane` against `MAX_GRAPH_CONTENT_WIDTH = 4,096 px` (`src/lib/graph/graphLayout.ts:L17`).

| Repository | Mode | Visible Nodes | Node Reduction | Peak Lanes (Width px) | Lane Reduction | Weighted File Coh. | Cluster-Only File Coh. | Commit Coh. | Hierarchy RAM |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **GitPulse** (5,000) | Flat `LaneSolver` | 5,000 | 0.0% | 49 (1,470 px) | 0.0% | 0.783 *(L0)* | — | 1.000 | — |
| **GitPulse** (5,000) | Pure Topo L3 | **102** | **98.0%** | **22** (660 px) | **55.1%** | 0.384 | 0.384 | 0.353 | 5.32 MB |
| **GitPulse** (5,000) | Module-Aware L3 | 2,711 | 45.8% | 37 (1,110 px) | 24.5% | **0.752** | **0.896** | **0.919** | 4.23 MB |
| **Manvi** (3,329) | Flat `LaneSolver` | 3,329 | 0.0% | 195 (5,850 px) *clips* | 0.0% | 0.770 *(L0)* | — | 1.000 | — |
| **Manvi** (3,329) | Pure Topo L3 | **70** | **97.9%** | **15** (450 px) | **92.3%** | 0.270 | 0.270 | 0.246 | 3.32 MB |
| **Manvi** (3,329) | Module-Aware L3 | 1,883 | 43.4% | 116 (3,480 px) *fits* | 40.5% | 0.719 | **0.824** | **0.895** | 2.93 MB |
| **DevCouncil** (5,000) | Flat `LaneSolver` | 5,000 | 0.0% | 329 (9,870 px) *clips* | 0.0% | 0.816 *(L0)* | — | 1.000 | — |
| **DevCouncil** (5,000) | Pure Topo L3 | **298** | **94.0%** | **164** (4,920 px) *clips* | **50.2%** | 0.426 | 0.419 | 0.389 | 4.76 MB |
| **DevCouncil** (5,000) | Module-Aware L3 | 2,206 | 55.9% | 174 (5,220 px) *clips* | 47.1% | 0.745 | **0.818** | **0.848** | 4.24 MB |

> **Why weighted overall file coherence is slightly lower than cluster-only coherence:** Even at Level 0 (individual commits), real commits that touch multiple micro-directories have an average single-commit file-locality coherence of **0.783** (GitPulse), **0.770** (Manvi), and **0.816** (DevCouncil). Unclustered multi-directory commits drag down the overall weighted average, while actual multi-commit clusters (`commit_count > 1`) maintain **0.818–0.896** file-locality coherence and **0.848–0.919** commit-majority coherence.

### 5.3 Per-Level Zoom Progression (Module-Aware vs. Pure Topological)

| Repository | Level | Pure Topo Nodes (Red. %) | Pure Topo Lanes | Pure Topo File Coh. | Module-Aware Nodes (Red. %) | Module-Aware Lanes | Module-Aware Cluster Coh. |
|---|---:|---:|---:|---:|---:|---:|---:|
| **GitPulse** | L1 | 1,574 (68.5%) | 49 | 0.597 | 3,582 (28.4%) | 49 | 0.976 |
| **GitPulse** | L2 | 822 (83.6%) | 48 | 0.548 | 3,378 (32.4%) | 48 | 0.966 |
| **GitPulse** | L3 | 102 (98.0%) | 22 | 0.384 | 2,711 (45.8%) | 37 | 0.896 |
| **Manvi** | L1 | 1,791 (46.2%) | 195 | 0.611 | 2,832 (14.9%) | 195 | 0.926 |
| **Manvi** | L2 | 721 (78.3%) | 117 | 0.456 | 2,538 (23.8%) | 158 | 0.919 |
| **Manvi** | L3 | 70 (97.9%) | 15 | 0.270 | 1,883 (43.4%) | 116 | 0.824 |
| **DevCouncil** | L1 | 2,872 (42.6%) | 328 | 0.679 | 4,203 (15.9%) | 328 | 0.948 |
| **DevCouncil** | L2 | 1,492 (70.2%) | 239 | 0.587 | 3,643 (27.1%) | 278 | 0.927 |
| **DevCouncil** | L3 | 298 (94.0%) | 164 | 0.426 | 2,206 (55.9%) | 174 | 0.818 |

### 5.4 Build Time, Layout Time & Steerable Cut Latency (`n = 12`, `warmup = 2`)

| Repository | Flat `LaneSolver` p50 (IQR) | Pure Topo Build p50 (IQR) | Pure Topo L3 Solve p50 | Module-Aware Build p50 (IQR) | Module-Aware L3 Solve p50 | Steerable `open` p50 / p95 | Steerable `close` p50 / p95 |
|---|---:|---:|---:|---:|---:|---:|---:|
| **GitPulse** | 7.50 ms (0.29 ms) | 62.29 ms (1.05 ms) | 0.55 ms | 129.24 ms (4.48 ms) | 15.88 ms | **24.89** / 26.24 ms | **17.28** / 19.18 ms |
| **Manvi** | 5.56 ms (0.08 ms) | 38.91 ms (1.88 ms) | 0.39 ms | 108.60 ms (3.33 ms) | 8.79 ms | **8.57** / 8.91 ms | **9.08** / 11.46 ms |
| **DevCouncil** | 10.42 ms (0.46 ms) | 57.93 ms (2.73 ms) | 1.77 ms | 134.31 ms (1.45 ms) | 15.18 ms | **16.36** / 16.67 ms | **15.22** / 15.59 ms |

- All steerable `open` and `close` operations (including full quotient projection and `LaneSolver` re-layout) finish in **8.57–24.89 ms p50**, comfortably beating the **< 50 ms median** interactive budget.
- Memory overhead for the full 4-level hierarchy + OID metadata cache is **4.08–6.10 MB** per 5,000-commit window.

---

## 6. Success Metrics & Refutation Gate Scorecard

| Criterion | Target / Gate | Result | Status |
|---|---|---|---|
| Visible node reduction >= 65% at coarsest zoom | >= 65% | Module-Aware L3: **43.4%–55.9%** (Pure Topo L3: **94.0%–98.0%**) | **Fail (Module-Aware)** / Pass (Topo) |
| Intra-cluster file-locality coherence > 0.75 (refute < 0.60) | > 0.75 (gate >= 0.60) | Module-Aware L3 clusters: **0.818–0.896** (overall: **0.719–0.752**; Pure Topo: **0.270–0.426**) | **Pass** on clusters & gate |
| Steerable cut open/close < 50 ms median (n >= 10) | < 50 ms p50 | **8.57–24.89 ms p50** (n = 12) | **Pass** |
| Cold metadata indexing <= 500 ms / 5,000 commits | <= 500 ms | **512.29 ms** (GitPulse), **356.95 ms** (Manvi), **367.16 ms** (DevCouncil) | **Gate triggered (GitPulse)** |
| Pure topological vs. module-aware complexity trade-off | Justify attribute cost | Pure Topo gives 2x higher compression (94–98%) in half the time, *but* destroys subsystem coherence (0.27–0.43) | **Hybrid warranted** |
| Default build unchanged without feature flag | 0 diff when off | Verified via `cargo check --no-default-features` | **Pass** |

---

## 7. Next Steps for Iteration 2 (`iterate`)

Rather than discarding module awareness or forcing a single clustering mode to serve both overview compression and subsystem drill-down, Iteration 2 should pursue three targeted changes:

1. **Asynchronous + persisted metadata indexing:** Move `CommitMetadataCache` to a background SQLite/WAL table keyed by commit OID (or read Git's changed-path Bloom filters / `gix` tree diffs incrementally) so cold graph opens never block on a 512 ms git CLI walk. Warm lookups already cost **3.4–8.3 ms**.
2. **Hybrid two-tier zoom (Topological L3 + Module-Aware L1–L2):**
   - Use **Pure Topological L3** for the coarsest overview zoom (achieving **94–98%** row reduction and **50–92%** lane reduction immediately with zero cold file-tree I/O), rendering each supernode with a stacked module-distribution summary bar once background metadata arrives.
   - Use **DevMap / directory Module-Aware clustering** at L1–L2 (where cluster coherence is **0.919–0.976**) when drilling into a time window or subsystem.
3. **Hierarchical module roll-up for DevCouncil-scale widths:** At L3, roll fine-grained micro-directories (`src-tauri/src/<mod>`) up into coarse DevMap domain groups (`backend`, `frontend`, `crates`, `docs`) and collapse parallel unmerged remote/agent tips sharing a fork base into fan-out supernodes so even 329-lane histories fit cleanly under the **4,096 px** canvas ceiling.

---

## 8. Reproduction Commands

```sh
# 1. Verify default build is completely unaffected (coarsening module not compiled)
cargo check --manifest-path src-tauri/Cargo.toml --no-default-features --lib

# 2. Run feature-gated integration tests
cargo test --manifest-path src-tauri/Cargo.toml \
  --no-default-features \
  --features research-graph-coarsening \
  --test graph_coarsening

# 3. Run repeated-run (n = 12) benchmarks across GitPulse, Manvi, and DevCouncil
CARGO_PROFILE_RELEASE_LTO=off \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
WAYLODE_RESEARCH_GRAPH_COARSENING=1 \
cargo bench --manifest-path src-tauri/Cargo.toml \
  --no-default-features \
  --features research-graph-coarsening \
  --bench graph_coarsening
```
