# Research Report 005: Topological Supernode Coarsening for Large History Graphs

- **Status / Decision**: `iterate`
- **Date**: 2026-12-17
- **Feature Flag**: Cargo feature `research-graph-coarsening` (off by default) + runtime env var `WAYLODE_RESEARCH_GRAPH_COARSENING=1`
- **Reproducible Command**: `node scripts/bench-graph-coarsening.mjs --trials 15 --window 5000 --write-report`
- **Host / Toolchain**: linux/x64 (4 vCPU), `rustc 1.100.1 (20ddd0171 2026-11-25)`, release optimization (`-O`), `n = 15` interleaved trials (2 warmup rounds)
- **Measured Commits**: GitPulse `719d9c429c`, Manvi `d995ce9371`, DevCouncil `b717f575cf`

## 1. Hypothesis and Refutation Criteria

### Hypothesis
Feature-gated topological supernode coarsening — combining **Context-Preserving Squash Merge (CSM)** bubbles (Kim et al., Githru, IEEE TVCG 2021) with maximal undecorated **linear commit chain** collapsing under **GrouseFlocks** edge/connectivity conservation invariants (Archambault et al., IEEE TVCG 2008) — reduces rendered rows by at least 50% on `HEAD` (and >= 35% on `--all`) and reduces peak active lane width across GitPulse, Manvi, and DevCouncil below the `4,096 px` canvas ceiling (`MAX_GRAPH_CONTENT_WIDTH`), with 100% ancestry conservation and median latency overhead <= 25 ms per 5,000-commit window.

### Refutation Gates
Mark the study `drop` or `iterate` if any of the following occur:
1. Row reduction is under **35%** on any test repository or scope.
2. Any ancestry or reachability conservation check fails (collapsed or partially expanded).
3. Median coarsening + lane-solve latency delta exceeds **50 ms above the empirical noise floor** (target: <= 25 ms).
4. **DevCouncil** still clips branch lanes past `MAX_GRAPH_CONTENT_WIDTH = 4,096 px`.

## 2. Literature Foundation

1. **Kim, H., Ko, H., & Seo, J. (2021).** *Githru: Visual Analytics for Understanding Software Development History Through Git Metadata Analysis.* IEEE Transactions on Visualization and Computer Graphics (TVCG), 27(2):656–666. DOI: `10.1109/TVCG.2020.3030414` (arXiv:2009.03115). Introduces stem reconstruction and Context-Preserving Squash Merge (CSM) to collapse merged side-branch bubbles into merge supernodes while preserving mainline temporal order and branch context.
2. **Elmqvist, N., & Fekete, J.-D. (2010).** *Hierarchical Aggregation for Information Visualization: Overview, Techniques, and Design Guidelines.* IEEE TVCG, 16(3):439–454. DOI: `10.1109/TVCG.2009.84`. Establishes multiscale visual aggregates with interactive per-aggregate drill-down.
3. **Archambault, D., Munzner, T., & Auber, D. (2007).** *TopoLayout: Multilevel Graph Layout by Topological Features.* IEEE TVCG, 13(2):305–317. DOI: `10.1109/TVCG.2007.46`.
4. **Archambault, D., Munzner, T., & Auber, D. (2008).** *GrouseFlocks: Steerable Exploration of Graph Hierarchy Space.* IEEE TVCG, 14(4):900–913. DOI: `10.1109/TVCG.2008.34`. Formalizes metanode hierarchy edge and connectivity conservation invariants for interactive expand/collapse.

## 3. Prototype Architecture

- **Pure Rust coarsening pass** (`src-tauri/src/graph/coarsen.rs`, gated behind `#[cfg(feature = "research-graph-coarsening")]`):
  - **Pass 1 (CSM Bubbles)**: Identifies commits exclusively dominated by a merge commit's non-first parent(s) (never mainline commits, never ref-decorated commits, never commits reachable from outside the bubble). Collapses each bubble into a `SupernodeKind::SquashMergeBubble` attached to its merge commit, preserving first-parent mainline ordering and eliding only provably transitive fork-base edges reachable from the merge's first parent.
  - **Pass 2 (Maximal Linear Chains)**: Collapses maximal undecorated, non-CSM, non-merge chains of length >= 2 (`out_degree == 1`, `in_degree == 1`) into `SupernodeKind::LinearChain` supernodes retaining head commit, tail commit, commit count, and timestamp span.
  - **Zero default-build impact**: `LaneSolver`, `simplify.rs`, `VisualCommitRow`, and `CommitGraphPayload` are completely unmodified when `research-graph-coarsening` is disabled.
- **Interactive renderer support** (`src/lib/canvas/GraphRenderer.ts`):
  - Opt-in `RenderOptions.coarseningEnabled` + `RenderOptions.supernodes` renders compact pill badges (`+N` for CSM bubbles, `N` for linear chains) and exposes `getSupernodeAtPoint`, `toggleSupernode`, `expandSupernode`, and `collapseSupernode` without mutating default rendering when disabled.

## 4. Empirical Benchmark Results (`n = 15`, 5,000-commit window)

### 4.1 Row Reduction and Ancestry Conservation

| Repository | Scope | Raw Rows | Coarsened Rows | Row Reduction | CSM Supernodes | Linear Supernodes | Ancestry Conservation |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | :--- |
| GitPulse | `head` | 5,000 | 1,172 | **76.6%** | 597 | 216 | 100% pass |
| GitPulse | `all` | 5,000 | 990 | **80.2%** | 430 | 194 | 100% pass |
| Manvi | `head` | 3,177 | 527 | **83.4%** | 252 | 86 | 100% pass |
| Manvi | `all` | 3,329 | 656 | **80.3%** | 252 | 97 | 100% pass |
| DevCouncil | `head` | 4,528 | 827 | **81.7%** | 421 | 156 | 100% pass |
| DevCouncil | `all` | 5,000 | 933 | **81.3%** | 51 | 91 | 100% pass |

### 4.2 Peak Lane Width and 4,096 px Canvas Ceiling (`MAX_GRAPH_CONTENT_WIDTH`)

Spacious density uses `laneWidth = 30 px`, `originX = 20 px`, `nodeRadius = 5 px`; compact density uses `laneWidth = 18 px`, `originX = 14 px`, `nodeRadius = 3.5 px`.

| Repository | Scope | Flat Peak Lanes | Coarsened Peak Lanes | Lane Reduction | Flat Width (Spacious) | Coarsened Width (Spacious) | Coarsened Width (Compact) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| GitPulse | `head` | 49 | 10 | **79.6%** | 1485 px (fits) | 315 px (fits) | 193.5 px (fits) |
| GitPulse | `all` | 49 | 48 | **2.0%** | 1485 px (fits) | 1455 px (fits) | 877.5 px (fits) |
| Manvi | `head` | 194 | 111 | **42.8%** | 5835 px (clips) | 3345 px (fits) | 2011.5 px (fits) |
| Manvi | `all` | 195 | 112 | **42.6%** | 5865 px (clips) | 3375 px (fits) | 2029.5 px (fits) |
| DevCouncil | `head` | 184 | 33 | **82.1%** | 5535 px (clips) | 1005 px (fits) | 607.5 px (fits) |
| DevCouncil | `all` | 329 | 176 | **46.5%** | 9885 px (clips) | 5295 px (**clips**) | 3181.5 px (fits) |

### 4.3 Latency Overhead and Noise Floor (ms, Median and IQR over `n = 15`)

Each interleaved trial measures `flat_A`, `coarsen + LaneSolver`, and `flat_B`. The empirical noise floor is the median (and IQR) of `|flat_B - flat_A|`.

| Repository | Scope | Flat `LaneSolver` ms (IQR) | Coarsen Only ms (IQR) | Coarsen + Solve ms (IQR) | Median Delta ms (IQR) | Noise Floor ms (IQR) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| GitPulse | `head` | 5.33 (0.73) | 8.88 (0.27) | 10.01 (0.47) | **+4.83** (0.62) | 0.69 (0.86) |
| GitPulse | `all` | 5.24 (0.70) | 8.69 (0.41) | 9.63 (0.47) | **+4.45** (0.44) | 0.57 (0.72) |
| Manvi | `head` | 3.61 (0.22) | 7.86 (0.11) | 8.46 (0.14) | **+4.83** (0.32) | 0.26 (0.22) |
| Manvi | `all` | 4.14 (0.60) | 8.92 (0.95) | 9.75 (1.02) | **+5.56** (0.35) | 0.38 (0.54) |
| DevCouncil | `head` | 4.77 (0.58) | 8.63 (0.41) | 9.47 (0.43) | **+4.58** (0.20) | 0.33 (0.53) |
| DevCouncil | `all` | 7.49 (0.36) | 8.32 (0.32) | 9.59 (0.34) | **+2.09** (0.45) | 0.51 (0.47) |

## 5. Gate Evaluation and Decision: `iterate`

| Gate / Success Metric | Target / Threshold | Observed | Status |
| :--- | :--- | :--- | :--- |
| Row reduction (`HEAD`) | >= 50% on all 3 repos | min **76.6%** | PASS |
| Row reduction (`--all`) | >= 35% on all 3 repos | min **80.2%** | PASS |
| Ancestry & reachability conservation | 100% (collapsed + partial expand) | **100% (6/6 + 60 property DAGs)** | PASS |
| Median latency overhead | <= 25 ms (refutation: > 50 ms + noise) | max **+5.56 ms** (noise <= 0.69 ms) | PASS |
| DevCouncil width < 4,096 px | Below `MAX_GRAPH_CONTENT_WIDTH` | `HEAD`: **1,005 px** (fits); `--all` compact: **3,181.5 px** (fits); `--all` spacious: **5,295 px** (**clips**) | **PARTIAL (triggers `iterate`)** |

### Verdict: `iterate`

Row reduction (76.6%–83.4%), ancestry conservation (100%), latency overhead (<= 5.56 ms median), DevCouncil HEAD width (1005 px), Manvi HEAD/all-ref width (3345–3375 px), and DevCouncil all-ref compact width (3181.5 px) all pass. However, DevCouncil all-ref in spacious density (30 px/lane) still clips past 4,096 px (5295 px across 176 lanes) because 402 named refs include ~175 concurrently open unmerged branches that cannot be hidden under the ref-preservation invariant.

### Recommended Next Iteration (before promotion out of feature flag)
1. **Stale / remote ref-group folding for all-ref views**: On DevCouncil `--all`, 402 named refs (mostly unmerged `origin/*` agent branches) keep ~175 concurrent ref-decorated tips alive. Grouping inactive remote-only ref tips by namespace/age into expandable ref-cluster supernodes (or switching wide all-ref graphs automatically to compact 18 px lane spacing, which already fits at 3,181.5 px < 4,096 px) will eliminate the remaining spacious-mode clipping without losing branch visibility.
2. **IPC & store wiring**: Once all-ref spacious clipping is resolved, add an opt-in `SupernodeMeta[]` payload field behind a versioned feature toggle so the Svelte commit list renders inline supernode badges alongside `GraphRenderer`.
