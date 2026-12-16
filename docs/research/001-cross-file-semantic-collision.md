# Research Report 001: Cross-File Semantic Collision Prediction via DevMap Blast-Cone Intersection

- **Date**: 2026-12-15
- **Status**: Completed
- **Decision**: **`drop`** (reject raw `blast_report` cone intersection under pre-registered refutation criteria; keep prototype feature-gated behind `research-semantic-collision` and `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`)
- **Prototype**: `src-tauri/src/insights/semantic_collision.rs` (feature `research-semantic-collision`, off in `default = ["gui"]`)
- **Integration tests**: `src-tauri/tests/research_semantic_collision.rs`
- **Replay benchmark**: `src-tauri/examples/research_semantic_collision_bench.rs`

---

## 1. Executive Summary

Parallel coding agents frequently edit disjoint files that pass textual `git merge-tree` checks yet break builds or runtime invariants after merge. Waylode currently detects only same-file symbol overlaps (`src-tauri/src/insights/entity_collision.rs:L1-L37`), path intersections (`src-tauri/src/insights/merge_conflicts.rs:L346-L414`), and textual merge conflicts via pairwise `git merge-tree` in `ObjectQuarantine` (`src-tauri/src/insights/merge_conflicts.rs:L183-L212`, `src-tauri/src/engine/object_quarantine.rs:L1-L29`). Meanwhile, `src-tauri/src/codeintel/blast.rs:L312-L406` exposes DevMap inbound dependency blast walks (`blast_report`) with zero callers in `src-tauri/src/insights/` or `src-tauri/src/hooks/`.

We implemented a strictly feature-gated prototype (`research-semantic-collision` + `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`) that intersects 1-hop (`k = 1`) and 2-hop (`k = 2`) DevMap inbound blast cones (`CodeintelBlastImpactedSymbol` and `CodeintelBlastFile`) across branch pairs while propagating `unattributed` ranges, `CodeintelBlastScope.refusals`, and `complete: false` honestly as `Inconclusive`. We evaluated it offline across `bharathvbcr/GitPulse`, `bharathvbcr/DevCouncil`, and `bharathvbcr/Manvi` (`n = 5` repeated runs per repository and configuration) against `diff-tree --name-only`, pairwise `git merge-tree` in `ObjectQuarantine`, and a lightweight Git churn heuristic.

**Outcome (`drop`)**: Raw DevMap blast-cone intersection **failed every pre-registered refutation gate**:
1. **Latency**: Median per-pair latency was **5,723–30,700 ms** even with a warm `StoreGraph` session (**6,924–30,475 ms** via cold `blast_report`), exceeding the **500 ms** ceiling by **11x–61x** above the `3.41–3.56 ms` wall-clock noise floor.
2. **Aggregate Precision**: Across all 48 evaluated disjoint-file merges, decided precision was **0.111** (`k = 1`: 1 TP, 8 FP) and **0.133** (`k = 2`: 2 TP, 13 FP) — well below the **0.30** refutation floor.
3. **Effective Recall**: Across all 10 disjoint semantic breakages (all in `GitPulse`), effective recall was **0.100** (`k = 1`: 1/10) and **0.200** (`k = 2`: 2/10) — below the **0.25** refutation floor, because 80–90% of breakages returned `Inconclusive` due to unattributed lines.
4. **False-Alarm Rate (FAR)**: On decided clean disjoint-file merges, FAR was **100.0%** across `DevCouncil` and `Manvi` (zero `TN` achieved because real diffs almost always contain module-level/unattributed lines). Even conservatively treating `Inconclusive` as a non-alarm, clean disjoint FAR was **30.8% (`k=1`) / 38.5% (`k=2`)** on `DevCouncil` and **26.7% (`k=1`) / 53.3% (`k=2`)** on `Manvi`, breaching the **25%** refutation ceiling.

---

## 2. Literature Summary

- **Merge-Bench (`arXiv:2605.25890`)**: Demonstrates that frontier LLMs resolve fewer than 60% of real-world merge conflicts across 11 programming languages, underscoring the value of preventing or flagging semantic conflicts before merge time rather than relying solely on post-hoc LLM repair.
- **AgenticFlict (`arXiv:2604.03551`)**: Empirically shows that parallel AI coding agents generate merge conflicts whose frequency and severity increase with branch churn, motivating pre-merge coordination signals in multi-agent worktree orchestrators like Waylode.
- **DeltaImpactFinder (`arXiv:1509.04207`, `DOI:10.1145/2811237.2811299`)**: Formulates static semantic conflict detection by computing forward/inbound impact sets from changed program elements across parallel branches and intersecting their dependency cones.
- **BUCOND / Static Build-Conflict Surveys (`arXiv:2310.04269`, `arXiv:2507.19432`)**: Review static and hybrid detectors for build and semantic merge conflicts, highlighting two recurring failure modes observed directly in our study: over-approximation via high-fan-in hub symbols (false alarms) and incomplete static graphs / unattributed edits (inconclusive or missed breakages).
- **Lightweight Git Churn Predictors (`DOI:10.1109/ESEM.2019.8870173`, Owhadi-Kareshk et al.)**: Show that inexpensive VCS metadata features (changed file counts, shared directories, and line churn) provide a strong, low-latency baseline for predicting merge conflict risk without building full program dependence graphs.

---

## 3. Hypothesis and Pre-Registered Refutation Criteria

- **Hypothesis**: Intersecting 1-hop (`k = 1`) or 2-hop (`k = 2`) DevMap inbound blast cones from `codeintel::blast::blast_report` across parallel branch diffs achieves `>= 0.60` precision and `>= 0.50` recall on disjoint-file semantic breakages while outperforming both `diff-tree --name-only` path intersection and pairwise `git merge-tree` baselines.
- **Refutation Criteria**: Reject (`drop` / do not adopt) if 1-hop and 2-hop blast-cone intersection exhibits any of:
  - Precision `< 0.30`
  - Recall `< 0.25`
  - False-alarm rate `> 25%` on clean disjoint-file merges across `GitPulse`, `DevCouncil`, and `Manvi`
  - Median per-pair analysis latency `> 500 ms` beyond the measured wall-clock noise floor.

---

## 4. Experimental Methodology

### 4.1 Hardware, Revisions, and Environment

- **Hardware**: 4-vCPU Intel Xeon CPU @ 2.30 GHz, 7.8 GiB RAM (Linux x86_64 sandbox).
- **Repositories & Indexed HEADs**:
  - `bharathvbcr/GitPulse` at `719d9c429cf5595b0bfb228b1f3e0cb59fba1afc`
  - `bharathvbcr/DevCouncil` at `cc203919bf8bde1f95d77e65649f8249374d5753`
  - `bharathvbcr/Manvi` at `dc28ce680607b1978a5186f368539063df7f37ae`
- **DevMap Indexes**: Built fresh at each repository's `HEAD` using `devmap` built from `/app/DevCouncil/rust/target/release/devmap` into the standard external DevMap state directory (zero tracked files modified in any repository).
- **Read-Only Git Safety**: All baseline merge checks reuse `ObjectQuarantine::open_stream` (`src-tauri/src/engine/object_quarantine.rs:L1-L29`); no refs, worktrees, or `.git/objects` are mutated.

### 4.2 Sampling and Ground-Truth Labeling

For each repository, the harness samples up to 200 recent two-parent merges (`git log --merges --max-count=200`) and filters to non-trivial merges where `merge-base(P1, P2)` is distinct from both parents and both sides change at least one file:
- **Disjoint-file merge**: `files(base..P1) ∩ files(base..P2) == ∅`.
- **Textual conflict**: `ObjectQuarantine::merge_candidate_until(P1, P2)` returns `MergeCandidate::Conflict`.
- **Semantic breakage (disjoint-file ground truth)**: Either (a) an "evil merge" where `merge-tree` reports `Clean` with tree `T_clean != T_actual`, or (b) a post-merge fixup commit within the next 3 first-parent commits whose subject contains a fix/revert/broken/compile/build/regress/hotfix/repair/ci keyword and whose changed files intersect `files(base..P1) ∪ files(base..P2)`.

### 4.3 Predictors Compared

1. **`diff_tree_path_intersection`**: Flags overlap iff `diff-tree -r --name-only` path sets intersect (`src-tauri/src/insights/merge_conflicts.rs:L346-L414`).
2. **`git_merge_tree_quarantine`**: Flags overlap iff `ObjectQuarantine` pairwise `git merge-tree` reports `Conflict` (`src-tauri/src/insights/merge_conflicts.rs:L183-L212`).
3. **`git_churn_heuristic`**: Lightweight VCS heuristic inspired by Owhadi-Kareshk et al. (`DOI:10.1109/ESEM.2019.8870173`), flagging merges with `shared_parent_dirs > 0 && total_changed_files >= 4 && total_line_churn >= 50`.
4. **`blast_cone_k1`** and **`blast_cone_k2`**: DevMap inbound blast-cone intersection (`src-tauri/src/insights/semantic_collision.rs`) over `CodeintelBlastImpactedSymbol` and `CodeintelBlastFile` at `k = 1` and `k = 2`. Per requirement 3, any pair with `shared_symbols.is_empty() && shared_files.is_empty()` and either side having `complete == false`, non-empty `unattributed`, or non-empty `refusals` returns `Inconclusive` rather than `Disjoint`.

### 4.4 Timing and Noise-Floor Protocol

- **Wall-clock noise floor**: 50 consecutive `git rev-parse HEAD` subprocess invocations per repository, reporting median and IQR (`3.41–3.56 ms`, IQR `0.13–0.23 ms`).
- **Repeated runs (`n = 5`)**: Baselines run across all non-trivial merges for 5 full iterations. Because `blast_cone_k1`/`k2` took 5.7–30.7 seconds *per pair* even with a warm `StoreGraph` session, the harness runs a full accuracy pass across all evaluated disjoint merges (`GitPulse`: 20/92 including 100% of all 10 breakages; `DevCouncil`: 13/13; `Manvi`: 15/44) followed by `n = 5` repeated timing runs over a deterministic stratified cohort (`cohort_n = 3` on GitPulse/Manvi, `cohort_n = 2` on DevCouncil), plus a separate `n = 10` cold `blast_report` API latency measurement per repo.

### 4.5 Reproduction Command

```bash
WAYLODE_RESEARCH_SEMANTIC_COLLISION=1 cargo run \
  --manifest-path src-tauri/Cargo.toml \
  --no-default-features \
  --features research-semantic-collision \
  --release \
  --example research_semantic_collision_bench -- \
  --runs 5 --max-merges 200 --repo GitPulse=/app/GitPulse --out /tmp/bench-final-gitpulse.json
```

---

## 5. Benchmark Results

### 5.1 Repository Corpus Summary

| Repository | Sampled 2-Parent | Non-Trivial | Disjoint Merges | Disjoint % | Textual Conflicts | Evil Clean Merges | Disjoint Semantic Breakages | Noise Floor Median (IQR) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `bharathvbcr/GitPulse` | 200 | 180 | 92 | 51.1% | 20 | 0 | 10 | 3.49 ms (0.18 ms) |
| `bharathvbcr/DevCouncil` | 200 | 195 | 13 | 6.7% | 143 | 0 | 0 | 3.56 ms (0.23 ms) |
| `bharathvbcr/Manvi` | 200 | 158 | 44 | 27.8% | 74 | 3 | 0 | 3.41 ms (0.13 ms) |

*(Note: Disjoint merge ratios match the pre-study baseline closely: GitPulse 51.1% vs 50.8%, DevCouncil 6.7% vs 6.7%, Manvi 27.8% vs 27.5%.)*

### 5.2 Per-Repository Predictor Comparison (Disjoint-File Merges & Latency Across `n = 5` Runs)

#### `bharathvbcr/GitPulse` (92 disjoint merges, 10 semantic breakages; blast evaluated on 20 disjoint merges including all 10 breakages)

| Predictor | TP | FP | FN | TN | Inc | Decided P | Decided R | Effective R* | Decided F1 | Clean FAR (Decided / Overall*) | Inc Rate | Median Latency (IQR) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `diff_tree_path_intersection` | 0 | 0 | 10 | 82 | 0 | 0.000 | 0.000 | 0.000 | 0.000 | 0.0% / 0.0% | 0.0% | 13.94 ms (0.07 ms) |
| `git_merge_tree_quarantine` | 0 | 0 | 10 | 82 | 0 | 0.000 | 0.000 | 0.000 | 0.000 | 0.0% / 0.0% | 0.0% | 1.19 ms (0.03 ms) |
| `git_churn_heuristic` | 3 | 46 | 7 | 36 | 0 | 0.061 | 0.300 | 0.300 | 0.102 | 56.1% / 56.1% | 0.0% | 86.67 ms (0.94 ms) |
| `blast_cone_k1` (warm) | 1 | 0 | 0 | 0 | 19 | 1.000 | 1.000 | 0.100 | 1.000 | 0.0% / 0.0% | 95.0% | 9,320.06 ms (408.11 ms) |
| `blast_cone_k2` (warm) | 2 | 0 | 0 | 0 | 18 | 1.000 | 1.000 | 0.200 | 1.000 | 0.0% / 0.0% | 90.0% | 9,631.35 ms (38.00 ms) |
| `blast_report` cold API (`n=10`) | — | — | — | — | — | — | — | — | — | — | — | 11,630.34 ms (3,593.19 ms) |

#### `bharathvbcr/DevCouncil` (13 disjoint merges, 0 semantic breakages; blast evaluated on all 13/13)

| Predictor | TP | FP | FN | TN | Inc | Decided P | Decided R | Decided F1 | Clean FAR (Decided / Overall*) | Inc Rate | Median Latency (IQR) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `diff_tree_path_intersection` | 0 | 0 | 0 | 13 | 0 | 0.000 | 0.000 | 0.000 | 0.0% / 0.0% | 0.0% | 16.18 ms (0.11 ms) |
| `git_merge_tree_quarantine` | 0 | 0 | 0 | 13 | 0 | 0.000 | 0.000 | 0.000 | 0.0% / 0.0% | 0.0% | 5.59 ms (0.10 ms) |
| `git_churn_heuristic` | 0 | 8 | 0 | 5 | 0 | 0.000 | 0.000 | 0.000 | 61.5% / 61.5% | 0.0% | 340.42 ms (6.05 ms) |
| `blast_cone_k1` (warm) | 0 | 4 | 0 | 0 | 9 | 0.000 | 0.000 | 0.000 | 100.0% / 30.8% | 69.2% | 29,859.94 ms (593.23 ms) |
| `blast_cone_k2` (warm) | 0 | 5 | 0 | 0 | 8 | 0.000 | 0.000 | 0.000 | 100.0% / 38.5% | 61.5% | 30,700.46 ms (224.38 ms) |
| `blast_report` cold API (`n=10`) | — | — | — | — | — | — | — | — | — | — | 30,475.03 ms (21,379.44 ms) |

#### `bharathvbcr/Manvi` (44 disjoint merges, 0 semantic breakages; blast evaluated on 15/44)

| Predictor | TP | FP | FN | TN | Inc | Decided P | Decided R | Decided F1 | Clean FAR (Decided / Overall*) | Inc Rate | Median Latency (IQR) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `diff_tree_path_intersection` | 0 | 0 | 0 | 44 | 0 | 0.000 | 0.000 | 0.000 | 0.0% / 0.0% | 0.0% | 11.86 ms (0.21 ms) |
| `git_merge_tree_quarantine` | 0 | 0 | 0 | 44 | 0 | 0.000 | 0.000 | 0.000 | 0.0% / 0.0% | 0.0% | 2.95 ms (0.03 ms) |
| `git_churn_heuristic` | 0 | 26 | 0 | 18 | 0 | 0.000 | 0.000 | 0.000 | 59.1% / 59.1% | 0.0% | 48.69 ms (0.88 ms) |
| `blast_cone_k1` (warm) | 0 | 4 | 0 | 0 | 11 | 0.000 | 0.000 | 0.000 | 100.0% / 26.7% | 73.3% | 5,723.07 ms (698.85 ms) |
| `blast_cone_k2` (warm) | 0 | 8 | 0 | 0 | 7 | 0.000 | 0.000 | 0.000 | 100.0% / 53.3% | 46.7% | 6,203.24 ms (410.10 ms) |
| `blast_report` cold API (`n=10`) | — | — | — | — | — | — | — | — | — | — | 6,924.12 ms (705.97 ms) |

*\*Note: "Effective R" counts inconclusive verdicts on true breakages as missed detections (`TP / total_breakages`). "Overall Clean FAR" conservatively treats inconclusive verdicts on clean merges as non-alarms (`FP / total_clean_evaluated`), whereas "Decided Clean FAR" is `FP / (FP + TN)`.*

### 5.3 All-Merges Baseline Comparison (Textual + Semantic)

On the full set of non-trivial merges (including overlapping-file merges), `git_merge_tree_quarantine` remains the strongest and fastest baseline:
- **GitPulse**: `git_merge_tree_quarantine` F1 = `0.615` (`P = 1.000, R = 0.444`, `1.19 ms`) vs `diff_tree_path_intersection` F1 = `0.526` (`13.94 ms`) vs `git_churn_heuristic` F1 = `0.418` (`86.67 ms`).
- **DevCouncil**: `git_merge_tree_quarantine` F1 = `1.000` (`5.59 ms`) vs `diff_tree_path_intersection` F1 = `0.880` (`16.18 ms`) vs `git_churn_heuristic` F1 = `0.859` (`340.42 ms`).
- **Manvi**: `git_merge_tree_quarantine` F1 = `0.980` (`2.95 ms`) vs `diff_tree_path_intersection` F1 = `0.806` (`11.86 ms`) vs `git_churn_heuristic` F1 = `0.710` (`48.69 ms`).

---

## 6. Refutation Gate Evaluation

| Refutation Criterion | Threshold | Observed `k = 1` (Aggregate / Per-Repo) | Observed `k = 2` (Aggregate / Per-Repo) | Gate Result |
|---|---|---|---|---|
| Precision | `< 0.30` rejects | **0.111** (1 TP / 9 alerts) | **0.133** (2 TP / 15 alerts) | **REFUTED** |
| Effective Recall | `< 0.25` rejects | **0.100** (1 / 10 breakages) | **0.200** (2 / 10 breakages) | **REFUTED** |
| Clean Disjoint FAR | `> 25%` rejects | **100%** decided; **30.8%** DevCouncil, **26.7%** Manvi overall | **100%** decided; **38.5%** DevCouncil, **53.3%** Manvi overall | **REFUTED** |
| Median Pair Latency (above noise floor) | `> 500 ms` rejects | **5,720 – 29,856 ms** (warm) | **6,200 – 30,697 ms** (warm) | **REFUTED** |

All four refutation criteria were triggered.

---

## 7. Error Analysis

1. **Pervasive Unattributed Lines Drive 47–95% Inconclusive Verdicts (0 `TN`)**:
   - In every evaluated repository, `dc_regress::blast` returned `complete: false` with refusals such as `"668 changed line(s) in 276 range(s) landed in no symbol the graph declares — module-level code has no inbound edges to walk, so the impact below is a lower bound"`.
   - Real branches routinely modify `use`/`import` statements, struct fields, Cargo/package manifests, Markdown docs, or top-level constants. Because our prototype refuses to launder `complete: false` into a clean verdict, zero clean disjoint merges could be certified `Disjoint`.
   - Additionally, 4 `DevCouncil` disjoint merges (`092396f5`, `3641d267`, `03244ea2`, `325cebbb`) exceeded `dc_regress`'s 4 MiB diff refusal cap (`4194304 bytes`) and returned `Inconclusive`.
2. **High-Fan-In Hub Symbols & Shared Test Harnesses Drive False Alarms**:
   - In `Manvi`, clean disjoint merges `1bd8f136` (PR #446), `3a339cfa` (PR #448), and `cdc70cf6` collided solely on `manvi/cmd/manvi/serve.go::serveCommandNotes`, while `d9cb67d5` and `ea1bd6fd` collided on integration test harnesses (`TestUnifiedPipeline*`, `TestOpenAICompatMalformedRecovery*`).
   - In `DevCouncil`, clean disjoint merges `a8b3d68f` ("Merge wave 3 lane go"), `2c42722e` (PR #199), and `d1590412` (PR #195) collided on central orchestrators (`prgate/evaluate.go::Evaluate`, `devmap-serve/src/protocol.rs::handle_stream_with_pool`, `verify/orchestrate.go::VerifyTask`) and test suites.
   - File-level `CodeintelBlastFile` intersection (`a1cc67c9`, `392ef2ed`, `d9cb67d5` at `k = 1`, `8c3b6ede` at `k = 2`) also produced false positives even when `shared_symbols_count == 0`.
3. **Genuine True Positives Exist, Showing Narrow Signal**:
   - On `GitPulse`, `ea7514bb` (`Merge branch 'term/nits-i' into term/nits`, followed by fixup `efdf27e5`) was detected at `k = 1` (2 shared files) and `k = 2` (2 shared symbols: `src-tauri/src/lib.rs::run` and `src-tauri/src/mcp/mod.rs::handle_tool_call`).
   - `d7ed463a` (`Merge branch 'main' into fix/agent-models-home`) was detected at `k = 2` via `src-tauri/src/lib.rs::run (L=2, R=1)`.
   - However, both overlaps also flowed through a high-fan-in entrypoint (`lib.rs::run`), illustrating why precision collapses as soon as the predictor runs on clean merges.
4. **Multi-Second Per-Pair Latency Root Cause**:
   - Even with `StoreGraph` opened once per repository (`with_warm_blast_session`), evaluating a single merge pair took **5.7 s** (`Manvi`), **9.3 s** (`GitPulse`), and **29.9 s** (`DevCouncil`) — orders of magnitude slower than `git merge-tree` in `ObjectQuarantine` (`1.2–5.6 ms`).
   - The dominant cost is `dc_regress::blast::blast_change_with_program` spawning git diff/blame attribution and traversing inbound edges across large repositories on every branch pair. This is fundamentally incompatible with interactive worktree polling or pre-tool hooks.

---

## 8. Decision and Next Steps

- **Explicit Decision**: **`drop`**.
- **Rationale**: Under the pre-registered refutation criteria, intersecting raw `codeintel::blast::blast_report` cones at `k = 1` or `k = 2` is rejected on all four axes (latency `11x–61x` over budget, aggregate precision `0.111–0.133 < 0.30`, effective recall `0.100–0.200 < 0.25`, and clean disjoint FAR `> 25%` on `DevCouncil` and `Manvi`). Waylode should **not** enable or ship this prototype in default builds, hooks, or UI.
- **Retention & Hygiene**: The prototype remains strictly isolated behind `--features research-semantic-collision` and `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`, compiling zero symbols in default `gui` and headless production builds.
- **Prerequisites if Revisited in Future Research**: Any future revisit would need a fundamentally different architecture rather than wrapping `blast_report`:
  1. An in-memory incremental symbol-graph daemon/cache eliminating per-pair SQLite + git attribution overhead to reach `< 100 ms` per pair.
  2. Symbol-only intersection (dropping coarse file-level intersections) combined with inverse-degree / hub-symbol suppression and test-only target filtering to cut false alarms on entrypoints (`lib.rs::run`, `serveCommandNotes`, `Evaluate`).
  3. Distinguishing benign non-code unattributed hunks (docs, comments, formatting) from unattributed executable code so clean merges can actually reach `complete: true` without sacrificing soundness.
