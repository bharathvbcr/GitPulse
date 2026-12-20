# Study 009: Semantic Collision Prediction (Hunk-Scoped Attribution & Multi-Hop CSR + DevMap AST)

- **Status:** Complete
- **Decision:** **`iterate`** (adopt unconditional hunk-scoped dirty-node attribution in `compute_worktree_dirty_nodes_readonly` immediately; iterate on the double-gated multi-hop CSR + DevMap MCP AST prototype in opt-in multi-agent trials before enabling by default)
- **Feature Gate:** Cargo feature `research-semantic-collision` (disabled in `default = ["gui"]` and `--no-default-features`) + runtime environment guard `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`
- **Prototype Surface:** `src-tauri/src/codeintel/worktree_overlay.rs`, `src-tauri/src/engine/research_semantic_collision/`, `src-tauri/src/engine/agent_bus.rs`, `src-tauri/examples/waylode-semantic-collision.rs`, `src-tauri/tests/research_semantic_collision.rs`, `src-tauri/tests/hunk_dirty_nodes.rs`

## 1. Problem Statement

Waylode's worktree collision radar currently suffers from two opposing accuracy failures:

1. **Whole-file dirty-node over-approximation (false positives):** `compute_worktree_dirty_nodes_readonly` (`src-tauri/src/codeintel/worktree_overlay.rs:L2011-L2031`) inserts every indexed symbol of every dirty file into `dirty_nodes` (`RoaringBitmap`) rather than scoping to diff-touched hunks, causing two agents editing disjoint functions in the same file to trigger false CSR semantic collision alerts.
2. **1-hop CSR blind spot and missing AST semantics (false negatives):** `compute_semantic_conflicts` (`src-tauri/src/engine/agent_bus.rs:L7056-L7111`) and `preflight_lane_change` (`src-tauri/src/engine/agent_bus.rs:L7921-L8005`) inspect only `same_csr_node` and 1-hop `csr.outgoing_edges` overlap, returning raw integer counts without symbol names, edge paths, multi-hop transitive blast radius, or AST breaking-change verification via `devmap::serve::call_mcp_tool`.

## 2. Falsifiable Hypothesis and Pre-Registered Refutation Criteria

### Hypothesis

Scoping `compute_worktree_dirty_nodes_readonly` to diff-touched line ranges via `dc_regress::change` and extending collision detection under `research-semantic-collision` with bounded k-hop CSR traversal plus optional bounded DevMap MCP AST checks (`devmap_semantic_conflicts`, `devmap_diff_check`, `devmap_breaking_check`) will eliminate disjoint-hunk false positives and catch multi-hop breaking edits within a 500 ms latency budget at 100 concurrent branches.

### Pre-Registered Refutation Thresholds

*Locked prior to prototype implementation; thresholds are never edited after benchmark runs begin.*

| Criterion | Pass Threshold | Refutation Condition (`drop` / redesign) |
| --- | --- | --- |
| Disjoint-hunk false-positive rate | `<= 10.0%` | `> 10.0%` disjoint-hunk false positives |
| Multi-hop breaking-change recall gain over 1-hop baseline | `>= +20.0 pp` | `< +20.0 pp` recall gain over 1-hop baseline |
| Median check latency at 100 branches (`n >= 5` interleaved runs) | `<= 500 ms` | `> 500 ms` median latency at 100 branches |
| Build, determinism, & safety contract | Off in default `gui` and `--no-default-features`, zero `Cargo.lock` diff, fail-closed without `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`, deterministic `BTreeMap`/`BTreeSet` output, `headless-build-contract.test.ts` green | Any build-contract failure, new crate dependency, fail-open env guard, or non-deterministic output |

## 3. Prototype Architecture and Guardrails

- **Unconditional Hunk-Scoped Dirty-Node Attribution (`worktree_overlay.rs`):** `compute_worktree_dirty_nodes_readonly` collects unified-0 diff hunks once per worktree (`git diff --unified=0 --no-color --no-ext-diff <base_or_HEAD> --`) and parses them via `dc_regress::change::parse_diff`. For modified files with post-image text and indexed non-file symbols, `StoredSymbol` byte spans are projected to 1-based line ranges via `devmap_extract::model::LineIndex`, and `CsrDigestLookup::matching_symbol_nodes` inserts only the CSR nodes for overlapping symbols (never pulling unrelated symbols via `by_file_hash`). Files lacking line attribution (deleted, added/untracked, binary, oversized, or unindexed spans) fall back cleanly to whole-file attribution.
- **Double-Gating:** All multi-hop CSR and DevMap MCP AST prototype code compiles only under `--features research-semantic-collision` (off in `default = ["gui"]` and `--no-default-features`, zero new crates in `Cargo.lock`) and refuses execution at runtime unless `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` is set (`require_runtime_flag`).
- **Precomputed Multi-Source k-Hop CSR Traversal (`multihop.rs`):** Runs one bounded multi-source BFS per worktree (`max_hops = 3`, `max_visited_per_worktree = 2048`) to build each lane's `RoaringBitmap` reachability cone and deterministic shortest-path `BTreeMap` parent pointers. Pairwise evaluation across 100 branches (`4,950` pairs) intersects bitmaps in microseconds and reconstructs bounded `CollisionPath` chains with human-readable symbol names via `CsrSymbolTable`.
- **Integration-Only DevMap MCP Delegation (`devmap_ast.rs`):** Wraps `devmap_semantic_conflicts`, `devmap_diff_check`, and `devmap_breaking_check` via `crate::devmap::serve::call_mcp_tool` with clamped timeouts (`50..=5000 ms`) and fail-open degradation when the external `devmap` binary is absent—embedding zero tree-sitter grammars.

## 4. Reproducible Benchmark Results

### Methodology

Executed via the standalone headless CLI harness with interleaved min-of-5 runs across **10, 50, and 100 concurrent Git branches** in isolated temporary repositories (zero mutations to `/app/GitPulse`), mixing disjoint-hunk pairs (two branches editing different functions in one shared file), 2-hop transitive breaking call chains (`entry -> mid -> leaf`), and independent branches:

```bash
WAYLODE_RESEARCH_SEMANTIC_COLLISION=1 cargo run --manifest-path src-tauri/Cargo.toml \
  --no-default-features --features research-semantic-collision \
  --example waylode-semantic-collision -- --runs 5 --format markdown
```

### Timing Noise Floor (`n = 5` runs)

- Median: **`0.000030 ms`** (`30 ns`)
- IQR (`Q3 - Q1`): **`0.000015 ms`** (`15 ns`)
- Min / Max: `0.000029 ms` / `0.003661 ms`

### Interleaved Min-of-5 Benchmark Table (unoptimized dev build, Linux x86_64)

| Branches | Disjoint-Hunk Pairs | Multi-Hop Pairs | Baseline FP | Proto FP | Baseline Recall (1-hop) | Proto Recall (k-hop) | Recall Gain (pp) | Baseline Median (ms) | Proto Min (ms) | Proto Median (ms) | Proto IQR (ms) | CPU Delta (ms) | Peak RSS (MiB) | Disk Delta (KiB) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 1 | 1 | 100.0% | **0.0%** | 0.0% | **100.0%** | **+100.0 pp** | 0.006 | 0.022 | **0.023** | 0.004 | 0.29 | 120.5 | 0.0 |
| 50 | 7 | 7 | 100.0% | **0.0%** | 0.0% | **100.0%** | **+100.0 pp** | 0.234 | 0.465 | **0.509** | 0.043 | 3.99 | 120.5 | 0.0 |
| 100 | 15 | 15 | 100.0% | **0.0%** | 0.0% | **100.0%** | **+100.0 pp** | 1.057 | 1.971 | **2.032** | 0.040 | 16.03 | 120.5 | 0.0 |

### Evaluation Against Pre-Registered Refutation Criteria

1. **Disjoint-hunk false-positive rate (`<= 10.0%`):** **PASS** — dropped from `100.0%` under whole-file attribution to **`0.0%`** across 10, 50, and 100 branches (verified both by `hunk_dirty_nodes` failing-before-fix test and live worktree scan in the harness).
2. **Multi-hop breaking-change recall gain (`>= +20.0 pp`):** **PASS** — **`+100.0 pp`** gain (`100.0%` vs `0.0%` 1-hop baseline) on 2-hop transitive call chains, with exact colliding symbol names and reconstructed edge paths.
3. **Median check latency at 100 branches (`<= 500 ms`):** **PASS** — **`2.032 ms`** median (`1.971 ms` min, `0.040 ms` IQR), **246x faster** than the 500 ms ceiling even in an unoptimized debug build, with `16.03 ms` CPU delta, `120.5 MiB` peak RSS, and `0.0 KiB` disk delta.
4. **Build, determinism, & safety contract:** **PASS** — `git diff src-tauri/Cargo.lock` is empty; fail-closed exit code `2` when `WAYLODE_RESEARCH_SEMANTIC_COLLISION` is unset; default and `--no-default-features` builds compile with zero prototype symbols; `BTreeMap`/`BTreeSet` deterministic output; zero working-tree or Git ref mutations.

## 5. Decision: `iterate`

We record an explicit **`iterate`** decision for the Study 009 research prototype (while shipping the unconditional hunk-scoped dirty-node attribution fix immediately):

- **Why not `drop`:** Every pre-registered refutation threshold passed by wide margins (`0.0%` disjoint-hunk FP vs `10.0%` cap; `+100.0 pp` multi-hop recall gain vs `+20.0 pp` floor; `2.032 ms` 100-branch latency vs `500 ms` ceiling; `0.0 KiB` disk overhead).
- **Why `iterate` before default-on production `adopt`:**
  1. **Real-world DevMap MCP AST calibration:** Run opt-in trials with the standalone `devmap` binary installed under `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` to measure `devmap_breaking_check` and `devmap_semantic_conflicts` precision/latency on real multi-language PRs and tune `devmap_mcp_timeout_ms`.
  2. **Hub-symbol noise filtering:** Evaluate `max_hops` (2 vs 3) and edge-kind filtering (e.g., ignoring low-confidence or utility logging hubs) on large production repos so transitive alerts stay high-signal before surfacing them in default radar/preflight UI payloads.
