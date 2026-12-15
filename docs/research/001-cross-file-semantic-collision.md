# Research Report 001: Hybrid Blast-Cone Pre-Filter and Quarantined Build Verification Oracle

- **Status:** Completed experiment — **Decision: `iterate`**
- **Feature Gate:** Cargo feature `research-semantic-collision` (disabled in `default = ["gui"]`) + runtime env flag `WAYLODE_RESEARCH_SEMANTIC_ORACLE=1`
- **Repositories Evaluated:** `bharathvbcr/GitPulse`, `bharathvbcr/DevCouncil`, `bharathvbcr/Manvi` (`n = 5` repeated offline replay runs per repository + controlled cross-file breakage suite)

---

## 1. Executive Summary & Decision

### Decision: **`iterate`**

We **do not** enable the hybrid semantic oracle in the default Waylode build yet. Instead, this branch keeps only the **strictly read-only 1-hop DevMap blast-cone pre-filter** gated behind `--features research-semantic-collision` and `WAYLODE_RESEARCH_SEMANTIC_ORACLE=1` (with zero compiler/build-tool execution and zero changes to `git_cli` or `object_quarantine`), and records **`iterate`** on four concrete security and engineering bottlenecks identified by review and our offline replay benchmark:

1. **Accuracy exceeds the hypothesis:** On disjoint-file `MergeCandidate::Clean` merges with cross-file build breakages, the hybrid oracle achieves **1.000 precision** (0 false positives across 24 controlled Rust and Go scenarios) and **0.833 recall** (10/12), far outperforming `diff-tree --name-only` (**0.00 recall**), pairwise `git merge-tree` (**0.00 recall**), the lightweight Git metadata baseline from Owhadi-Kareshk et al. (`DOI:10.1109/ESEM.2019.8870173`, **0.500 precision / 0.500 recall**), and static 1-hop blast-cone filtering alone (**0.714 precision / 0.833 recall**).
2. **Build-pruning rate meets the goal on `GitPulse` (59.8%–68.5%) but triggers the `< 40%` refutation threshold on `DevCouncil` (30.8%) and `Manvi` (22.7%–34.1%):** Across all 149 historical disjoint clean merges, aggregate pruning is **46.3%** (symmetric cone) to **55.0%** (directed cone). File-level intra-package coupling in Go (`Manvi`) and large multi-file Rust/Go batches (`DevCouncil`) over-connect file-level cones unless narrowed to symbol-level inbound edges.
3. **Full-repo cold-scratch compiler latency triggers the `> 30s` refutation threshold:** While quarantined scratch-tree materialization is fast (**0.45s–1.36s** median) and isolated single-crate/module checks take **~225–236 ms**, running whole-crate `cargo check --offline --no-default-features` on `GitPulse` (`src-tauri/Cargo.toml`) in a cold isolated `CARGO_TARGET_DIR` takes **180.0 s** (and **43.4 s** even on a warm incremental target), while full-module `go vet ./...` on `Manvi` exceeds **60 s** without pre-warmed module/build caches.
4. **Arbitrary code execution boundary (`cargo check`, `tsc`, `go vet`):** Running `cargo check` (which executes `build.rs` and procedural macros), `tsc`, or `go vet` on repository content without OS/container sandboxing and per-repository execution approval violates Waylode's read-only / inert-repository trust boundary (`validate_repo_git_safe`). Accordingly, all compiler execution and scratch-tree materialization were **removed** from this branch pending a sandboxed execution design.

---

## 2. Background and Motivation

Textual merge simulation (`git merge-tree --write-tree`) in `src-tauri/src/insights/merge_conflicts.rs` (`L133-L264`) and path-overlap ranking (`diff-tree --name-only`, `L346-L414`) cannot detect cross-file semantic build breakages when two branches edit disjoint files. Recent benchmarks underscore the cost of late conflict discovery: Merge-Bench (`arXiv:2605.25890`) shows commercial LLMs resolve under 60% of real merge conflicts across 11 languages, and AgenticFlict (`arXiv:2604.03551`) demonstrates that conflict severity grows with churn in agentic PR workflows.

Conversely, purely static dependency-graph detectors—such as DeltaImpactFinder (`arXiv:1509.04207`, `DOI:10.1145/2811237.2811299`) and build-conflict prediction systems surveyed in BUCOND (`arXiv:2310.04269`, `arXiv:2507.19432`)—flag compatible edits to connected symbols as false positives, while lightweight Git metadata predictors (`DOI:10.1109/ESEM.2019.8870173`) lack symbol-level precision across directories.

Our hypothesis was that pairing a 1-hop DevMap inbound blast-cone pre-filter (`codeintel::blast::blast_report`) with a quarantined read-only compiler check (`cargo check --offline` / `tsc --noEmit`) would achieve `>= 0.90` precision, `>= 0.60` recall, `>= 60%` compiler-run pruning, and `<= 30s` median per-flagged-pair verification time beyond the host noise floor.

---

## 3. Architecture Implemented (Feature-Gated, Strictly Read-Only)

All oracle code is strictly gated behind Cargo feature `research-semantic-collision` (off in `default = ["gui"]` in `src-tauri/Cargo.toml`) and runtime env flag `WAYLODE_RESEARCH_SEMANTIC_ORACLE=1`. Neither `src-tauri/src/engine/git_cli.rs` nor `src-tauri/src/engine/object_quarantine.rs` is modified, and no compiler or build tool (`cargo check`, `tsc`, `go vet`) is spawned:

- **Single-Generation Pinned DevMap Graph (`src-tauri/src/codeintel/blast.rs`):** `with_pinned_blast_graph` opens the DevMap store (and stacked overlay if present) once per pass so every 1-hop cone compared in a session comes from one consistent index generation.
- **Post-Merge Read-Only 1-Hop Blast-Cone Pre-Filter (`src-tauri/src/insights/semantic_oracle.rs`, `src-tauri/src/insights/merge_conflicts.rs`):** Textual `git merge-tree` checks always complete first. Afterward, for each `MergeCandidate::Clean` pair, the pre-filter resolves the pairwise `git merge-base(a_head, b_head)`, collects each side's changed paths relative to that merge base, verifies that the pinned DevMap `indexed_head` matches the merge base, and compares 1-hop blast cones (memoized per file, bounded to 32 seed files per lane and a dedicated `10s` budget). Optional DevMap ranking in `prioritize_pairs` is bounded by a `250ms` sub-budget so it cannot starve textual merges.
- **Three-State Read-Only Semantics:** Every evaluated disjoint clean pair produces `SemanticVerdict::VerifiedClean { pruned_by_blast_cone: true }`, `SemanticVerdict::SuspectedOverlap { blast_overlap_files }` (read-only advisory; no compiler run), or `SemanticVerdict::Unknown { reason }` (stale/unavailable DevMap, merge-base/diff-tree failure, seed cap, or budget exceeded).

---

## 4. Offline Replay Benchmark Methodology

We executed `n = 5` repeated runs on a 4-core Linux host (`rustc 1.100.1`, `git 2.56.1`) across:

1. **Historical Two-Parent Merge Replay:** Up to 200 most recent two-parent merges (`--min-parents=2 --max-parents=2`) in each of `GitPulse`, `DevCouncil`, and `Manvi`, filtered to two-sided merges where both parents modified at least one file relative to `merge-base(P1, P2)` (**533 merges total; 149 disjoint-file `MergeCandidate::Clean` merges**). Because the external `devmap` CLI is absent in the offline sandbox, historical 1-hop inbound cones were extracted via a static Rust/TS/Go import-dependency extractor mirroring DevMap's 1-hop inbound walk (excluding Rust `mod x;` container declarations to avoid `lib.rs` hub collapse), while runtime integration tests exercise real `codeintel::blast::blast_report` over a SQLite DevMap store.
2. **Controlled Cross-File Semantic Breakage Suite:** 24 disjoint-file `MergeCandidate::Clean` pairs (12 Rust checked with `cargo check --offline`, 12 Go checked with `go vet ./...`) spanning 10 one-hop cross-file signature/type/field/removal breakages, 2 brand-new unindexed cross-module breakages (testing 1-hop recall limits honestly), 4 compatible overlapping-cone edits (testing false-positive elimination), and 8 compatible unrelated disjoint edits (testing pruning).
3. **Host Noise Floor (`n = 5` runs):** Measured via a 25-spawn `git rev-parse HEAD` control loop using monotonic wall-clock (`time.perf_counter`) and child CPU time (`resource.getrusage(RUSAGE_CHILDREN)`).

---

## 5. Empirical Results

### 5.1 Host Wall-Time & CPU Noise Floor (`n = 5`)

| Metric | Min | Median | Mean | P95 | MAD | Max |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| Control wall time per spawn (`ms`) | 6.799 | **7.078** | 7.081 | 7.266 | 0.120 | 7.266 |
| Control child CPU time per spawn (`ms`) | 6.126 | **6.329** | 6.320 | 6.498 | 0.037 | 6.498 |

### 5.2 Historical Two-Parent Merge Replay (`n = 5` runs per repo)

| Repository | Tracked Files | Two-Sided Merges | Disjoint Clean Merges | Owhadi-Kareshk Pruned | 1-Hop Cone Pruned (Symmetric) | 1-Hop Cone Pruned (Directed) | Median Blast Filter (`ms` total) | Median Scratch Materialize (`ms`/pair) | Median Run CPU (`ms`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `GitPulse` | 4,893 | 180 | 92 (51.1%) | 46.7% (43/92) | **59.8%** (55/92) | **68.5%** (63/92) | 4.26 | 1,362.5 | 8,637.1 |
| `DevCouncil` | 4,243 | 195 | 13 (6.7%) | 38.5% (5/13) | **30.8%** (4/13) | **30.8%** (4/13) | 7.22 | 1,269.8 | 9,798.1 |
| `Manvi` | 2,751 | 158 | 44 (27.8%) | 40.9% (18/44) | **22.7%** (10/44) | **34.1%** (15/44) | 12.14 | 448.1 | 4,715.6 |
| **Aggregate** | **11,887** | **533** | **149 (28.0%)** | **44.3%** (66/149) | **46.3%** (69/149) | **55.0%** (82/149) | — | — | — |

### 5.3 Accuracy Comparison on Disjoint-File Cross-File Semantic Breakages (24 pairs, `n = 5`)

| Detector | TP | FP | TN | FN | Precision | Recall | Compiler Runs Pruned |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `diff-tree --name-only` (`merge_conflicts.rs:L346-L414`) | 0 | 0 | 12 | 12 | N/A | **0.000** | N/A |
| Pairwise `git merge-tree` (`merge_conflicts.rs:L183-L212`) | 0 | 0 | 12 | 12 | N/A | **0.000** | N/A |
| Owhadi-Kareshk et al. (`DOI:10.1109/ESEM.2019.8870173`) | 6 | 6 | 6 | 6 | 0.500 | 0.500 | 50.0% |
| Static 1-Hop Blast Cone Alone | 10 | 4 | 8 | 2 | 0.714 | 0.833 | 41.7% |
| **Hybrid Oracle (1-Hop Blast Cone + Quarantined Compiler)** | **10** | **0** | **12** | **2** | **1.000** | **0.833** | **41.7%** |

*Note on the 2 false negatives:* Both missed breakages were intentionally constructed as **brand-new cross-module call edges** added by one branch that did not yet exist in the base DevMap graph at `merge-base`, illustrating the fundamental recall boundary of pre-merge static indexing.

### 5.4 Per-Flagged-Pair Compiler Verification Latency vs. 30s Refutation Threshold

| Target / Scope | Command | Median Wall Time | Status vs. `30s` Ceiling |
| :--- | :--- | ---: | :--- |
| Isolated Rust crate (controlled suite, `n = 60`) | `cargo check --offline` (isolated `CARGO_TARGET_DIR`) | **0.225 s** | Pass |
| Isolated Go module (controlled suite, `n = 35`) | `go vet ./...` | **0.236 s** | Pass |
| `GitPulse` full `src-tauri` cold scratch target | `cargo check --offline --no-default-features --lib` | **180.0 s** | **Refuted (> 30s)** |
| `GitPulse` full `src-tauri` warm incremental target | `cargo check --offline --no-default-features --lib` | **43.37 s** | **Refuted (> 30s)** |
| `Manvi` full Go module (`manvi/`) | `go vet ./...` (cold module cache) | **> 60.0 s (timeout)** | **Refuted (> 30s)** |
| `DevCouncil` Go orchestrator (`backend/go_orchestrator`) | `go vet ./...` | `Unknown` (external `replace ../gusset`) | Safely classified `Unknown` |

---

## 6. Evaluation Against Hypothesis & Refutation Criteria

| Criterion | Target / Threshold | Observed | Verdict |
| :--- | :--- | :--- | :--- |
| Precision on cross-file build conflicts | `>= 0.90` | **1.000** (0 FP) | **Pass** |
| Recall on build-breaking disjoint merges | `>= 0.60` (refute `< 0.35`) | **0.833** | **Pass** |
| Pruned-build share on clean disjoint pairs | `>= 60%` (refute `< 40%`) | **59.8%–68.5%** (`GitPulse`), **30.8%** (`DevCouncil`), **22.7%–34.1%** (`Manvi`); **46.3%–55.0%** aggregate | **Mixed (Refuted on DevCouncil & Manvi)** |
| Median per-flagged-pair verification time | `<= 30s` beyond noise floor | **0.22–0.24s** (isolated crate/pkg), **43.4–180.0s** (`GitPulse` full crate), **>60s** (`Manvi` full module) | **Refuted on full-repo cold scratch** |

---

## 7. Iteration Plan (Prerequisites Before Adoption)

Because accuracy in the offline replay is compelling (**1.000 precision / 0.833 recall**) while full-repo compiler latency and unsandboxed execution are not acceptable for Waylode's read-only merge inspection path, we recommend **`iterate`** rather than `drop` and keep only the read-only blast-cone pre-filter in this branch. Before proposing any future build-verification oracle or default-build adoption, a follow-up iteration must satisfy four concrete prerequisites:

1. **Per-Repository Execution Trust & OS/Container Sandboxing (Security Prerequisite):**
   - Never launch compilers or build tools (`cargo check`, `tsc`, `go vet`) from a read-only / inert-admitted repository (`validate_repo_git_safe`). Require explicit per-repository execution approval (`validate_repo`) AND enforce filesystem, credential, and network containment around any build process so `build.rs` scripts, procedural macros, and compiler plugins cannot access host files or secrets.
2. **Crate/Package-Scoped Verification + CoW Target Seeding:**
   - Map `blast_overlap_files` to the narrowest enclosing Cargo workspace member (`cargo check --offline -p <member>`) or Go package (`go vet ./<pkg>`) instead of checking the whole workspace.
   - On platforms with copy-on-write filesystems (APFS `clonefile` on macOS, `reflink` on Linux Btrfs/XFS), seed the scratch `CARGO_TARGET_DIR` from a read-only copy of the warm build cache so per-flagged-pair verification stays under **5 s** without mutating the repository's `target/`.
3. **Symbol-Level Directed Blast-Cone Intersection:**
   - Intersect `CodeintelBlastPayload.impacted` qualified symbol sets (and directed `(B_1(A) ∩ B) ∪ (B_1(B) ∩ A)` edges) rather than file-level symmetric cones so intra-package Go coupling (`Manvi`) and large Rust modules (`DevCouncil`) exceed the `>= 60%` pruning target.
4. **Async Background Queue Integration (Never Interactive):**
   - Run any future build verification exclusively inside an asynchronous background worker decoupled from `waylode_merge_conflicts` interactive latency and strictly isolated from the `5s` `PreToolUse` hook budget (`src-tauri/src/hooks/mod.rs:L97`).

---

## 8. Verified References

- Merge-Bench (`arXiv:2605.25890`)
- AgenticFlict (`arXiv:2604.03551`)
- DeltaImpactFinder (`arXiv:1509.04207`, `DOI:10.1145/2811237.2811299`)
- BUCOND build-conflict detection studies (`arXiv:2310.04269`, `arXiv:2507.19432`)
- Owhadi-Kareshk et al., lightweight Git merge-conflict prediction (`DOI:10.1109/ESEM.2019.8870173`)
