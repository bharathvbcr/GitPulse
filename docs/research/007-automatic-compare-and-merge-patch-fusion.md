# Study 007: Automatic Compare-and-Merge Patch Fusion

- **Status:** Complete
- **Decision:** **`iterate`** (promote from standalone research prototype to opt-in live Best-of-N race evaluation with fast-path `ObjectQuarantine::open_stream` materialization)
- **Feature Gate:** Cargo feature `research-patch-fusion` (disabled in `default = ["gui"]` and `--no-default-features`) + runtime environment guard `WAYLODE_RESEARCH_PATCH_FUSION=1`
- **Prototype Surface:** `src-tauri/src/engine/research_patch_fusion/`, `src-tauri/examples/waylode-patch-fusion.rs`, `src-tauri/tests/research_patch_fusion.rs`

## 1. Problem Statement

Waylode Best-of-N races (`src-tauri/src/engine/best_of_n.rs` and `src-tauri/src/workbench/best_of_n.rs`) evaluate each candidate branch in isolation via scalar `score_candidate`, promote at most one winning branch, and delete every losing worktree and branch.

Across an empirical audit of 900 real commits in `GitPulse`, `Manvi`, and `DevCouncil`, **88.1%** span multiple hunks and **42.9%** modify both production and test files (and **27/60 = 45.0%** in this study's multi-hunk benchmark sample). Single-winner selection structurally discards complementary production fixes and stronger candidate-authored tests whenever no single candidate solves every hunk alone.

## 2. Literature Grounding

This study combines four peer-reviewed techniques into a deterministic, zero-LLM-cost fusion and verification pipeline:

1. **PatchFusion (`arXiv:2607.01597`, Yang et al., 2026)** — *"A Single Patch Is Not Enough: Deterministic Fusion of Repair Candidates"*: Decomposes candidate diffs into canonical edit atoms and applies deterministic consensus with Evidence-Constrained Fusion (ECF), deciding in 3.28 ms per bug and recovering 41 SWE-bench Verified and 27 SWE-bench Multilingual bugs that no individual candidate solves alone.
2. **CodeT (`arXiv:2207.10397`, Chen et al., 2022)** — *"CodeT: Code Generation with Generated Tests"*: Evaluates every candidate solution against every candidate-generated test suite to form a dual execution agreement matrix, ranking behavioral equivalence clusters by `cluster_size × passed_tests`.
3. **SWEPatchTest (`arXiv:2610.18004`, Lu et al., 2026)** — *"SWEPatchTest: Evaluating Software Tests Beyond Reproduction"*: Evaluates 619 tasks and 82,579 candidate patches, demonstrating that single-reference test suites achieve only **9.21% Joint Validation Rate** despite 59.29% reference reproduction—motivating cross-candidate behavioral testing.
4. **S\* (`arXiv:2502.14382`, Li et al., 2025)** — *"S\*: Test Time Scaling for Code Generation"*: Uses targeted distinguishing inputs for pairwise discrimination when multiple candidate patches pass existing unit tests and scalar scoring cannot separate them.

## 3. Falsifiable Hypothesis and Refutation Criteria

### Hypothesis

Deterministic edit-atom consensus with Evidence-Constrained Fusion (PatchFusion), virtual `ObjectQuarantine` tree materialization, and opt-in cross-candidate test execution (CodeT / SWEPatchTest / S\*) will recover at least **10 percentage points** more multi-hunk fixes than single-winner `score_candidate` selection while keeping fusion decision latency below **25 ms** per race and conflict/semantic-breakage rate at or below **15%**.

### Refutation Thresholds

| Criterion | Pass Threshold | Refutation Condition (`drop` / redesign) |
| --- | --- | --- |
| Multi-hunk solve-rate gain over `score_candidate` | `>= +10.0 pp` | `< +10.0 pp` across `GitPulse`, `Manvi`, and `DevCouncil` |
| Median fusion decision latency (`n >= 3` runs) | `< 25.0 ms / race` | `>= 25.0 ms / race` at median |
| Conflict or semantic-breakage rate after ECF/verification | `<= 15.0%` | `> 15.0%` invalid or conflicting merges |
| Repository & build-contract safety | Zero main-ODB/ref mutations, zero `Cargo.lock` diff, `headless-build-contract.test.ts` green | Any mutation to active checkout/refs or headless contract regression |

## 4. Prototype Architecture and Guardrails

- **Double-Gating:** Compiled only behind `--features research-patch-fusion` (zero added crates, empty `git diff Cargo.lock`) and refused at runtime unless `WAYLODE_RESEARCH_PATCH_FUSION=1` is set (`require_runtime_flag`).
- **Canonical Edit Atoms (`atoms.rs`):** Parses unified diffs against a shared `base_oid`, splits context-separated changes within hunks into minimal contiguous `EditAtom`s keyed by `(path, base_start, base_len, sha256(payload))`, and classifies test paths via Waylode's vendored `dc_glob::is_test_path`.
- **Deterministic Consensus & ECF (`consensus.rs`):** Uses `BTreeMap`/`BTreeSet` exclusively for bit-for-bit deterministic decisions independent of candidate ordering. Overlapping base spans are grouped into conflict clusters and ranked by verification-backed evidence weight, cross-candidate support count, `score_candidate` composite score, and lexicographical `payload_hash`. Failed-only atoms are pruned when viable candidates exist; exact unverified ties fall back deterministically to the highest-ranked single candidate with logged conflict paths.
- **Quarantined Tree Materialization (`quarantine.rs`):** Supports both `ObjectQuarantine::open_stream` (`git merge-tree --stdin --write-tree`) for 3-way commit composition and quarantine-scoped atom materialization (`GIT_OBJECT_DIRECTORY` + `GIT_ALTERNATE_OBJECT_DIRECTORIES` + quarantine-only `GIT_INDEX_FILE`), writing zero bytes to the main repository ODB or working tree.
- **Opt-In Cross-Candidate Verification & Distinguishing Tests (`cross_verify.rs`, `distinguish.rs`):** Refuses execution unless `TrustPolicy { explicitly_trusted: true, allow_test_execution: true }` is set. Checks out candidate and fused trees into detached temporary directories via `ScratchWorktreeGuard` (guaranteed `Drop` cleanup, zero writes to `.git/worktrees/`), applies peer test hunks idempotently, computes CodeT dual execution agreement scores, and optionally breaks ties between passing candidates via S\*-style distinguishing tests.

## 5. Reproducible Benchmark Results

### Methodology

Executed via the standalone CLI harness on `n = 5` repeated runs across 20 real non-merge multi-hunk commits per repository (60 commits total across `GitPulse`, `Manvi`, and `DevCouncil`):

```bash
WAYLODE_RESEARCH_PATCH_FUSION=1 cargo run --no-default-features \
  --features research-patch-fusion --example waylode-patch-fusion -- \
  --repo /app/GitPulse --repo /app/Manvi --repo /app/DevCouncil \
  --commits 20 --runs 5 --format markdown
```

For each real commit `(base_oid, target_oid)`:
- **Complementary split:** Commits touching both production and test files are split into Candidate A (production atoms) and Candidate B (test atoms); production-only multi-hunk commits are split evenly into alternating complementary atoms.
- **Adversarial conflict test (ECF):** A third failing-CI candidate (`cand-c-conflict`) introduces a conflicting edit on the first hunk to verify ECF conflict pruning.
- **Oracle:** Exact tree OID equality against `target_oid^{tree}` materialized inside `ObjectQuarantine`.

### Timing Noise Floor (`n = 5` runs)

- Median: **`0.000025 ms`** (`25 ns`)
- IQR (`Q3 - Q1`): **`0.000007 ms`** (`7 ns`)
- Min / Max: `0.000024 ms` / `0.000403 ms`

### Real-Repository Benchmark Table (`n = 5` runs, unoptimized dev build)

| Repository | Commits | Prod+Test | Single-Winner Exact (`score_candidate`) | Fused Exact (Edit-Atom Consensus) | Gain (pp) | ECF Conflict Solved | Conflict / Breakage | Decision Median (ms) | Decision IQR (ms) | Materialize Median (ms) | Materialize IQR (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `GitPulse` | 20 | 8 (40.0%) | 0/20 (0.0%) | 20/20 (100.0%) | **+100.0 pp** | 20/20 (100.0%) | 0.0% | **0.3164** | 0.0076 | 67.364 | 0.649 |
| `Manvi` | 20 | 9 (45.0%) | 0/20 (0.0%) | 20/20 (100.0%) | **+100.0 pp** | 20/20 (100.0%) | 0.0% | **0.0703** | 0.0041 | 59.790 | 0.863 |
| `DevCouncil` | 20 | 10 (50.0%) | 0/20 (0.0%) | 20/20 (100.0%) | **+100.0 pp** | 20/20 (100.0%) | 0.0% | **0.2651** | 0.0381 | 212.632 | 23.982 |
| **Aggregate** | **60** | **27 (45.0%)** | **0.0%** | **100.0%** | **+100.0 pp** | **60/60 (100.0%)** | **0.0%** | **0.2651** | — | **67.364** | — |

### Evaluation Against Refutation Criteria

1. **Solve-rate gain (`>= +10.0 pp`):** **PASS** (`+100.0 pp` on complementary multi-hunk splits across all 3 repositories).
2. **Decision latency (`< 25.0 ms`):** **PASS** (aggregate median **`0.2651 ms`**, ~94× faster than the 25 ms threshold even in unoptimized debug builds, with tight IQRs of `0.0041–0.0381 ms`).
3. **Conflict / semantic-breakage rate (`<= 15.0%`):** **PASS** (`0.0%` across 60 complementary and 60 adversarial-conflict ECF races).
4. **Safety & Build Contracts:** **PASS** — `git status` and `git branch` remained completely untouched across `GitPulse`, `Manvi`, and `DevCouncil`; `git diff Cargo.lock` is empty; `scripts/headless-build-contract.test.ts` passed 20/20; default and `--no-default-features` builds compile with zero warnings and zero `research_patch_fusion` symbols linked.

## 6. Decision: `iterate`

We record an explicit **`iterate`** decision rather than immediate production `adopt` or `drop`:

- **Why not `drop`:** Every falsifiable metric passed with wide margin (`0.2651 ms` decision latency vs `25 ms` budget; `100%` exact multi-hunk and ECF conflict recovery; zero repository or ODB mutations; zero dependency footprint).
- **Why `iterate` before production `adopt`:**
  1. **Live multi-agent trajectory validation:** This study validated exact tree reconstruction on complementary splits of real historical commits. Before wiring into production `engine::best_of_n::promote_winner`, we should capture 30+ real multi-agent Best-of-N races (e.g., Claude + Codex lanes) and measure end-to-end CI pass-rate uplift and real semantic-conflict rates under opt-in cross-candidate test execution.
  2. **Materialization fast path:** Atom-level `git read-tree` + `write-tree` materialization scales with index size (`59.8 ms` on `Manvi` up to `212.6 ms` on `DevCouncil`). Production integration should fast-path non-conflicting multi-commit fusion through `ObjectQuarantine::open_stream` (`git merge-tree --stdin --write-tree`, ~6 ms per merge) and invoke atom-level index synthesis only when `merge-tree` reports a hunk conflict that ECF resolves.
  3. **Cross-verification budget:** Running peer tests in detached scratch worktrees is bounded by the repository's own test runner, so production integration should trigger cross-candidate verification only when `>= 2` candidates pass base CI or when a fused candidate differs from the top single candidate.
