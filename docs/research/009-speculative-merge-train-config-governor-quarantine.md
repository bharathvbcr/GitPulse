# Study 009: Speculative Merge Train Config, Load Governor Gating, and Quarantine Isolation

- **Status:** Complete
- **Decision:** **`iterate`** (ship opt-in configuration wiring, `can_parallel_bisect()` load-governor gating, and strict quarantine isolation immediately; keep `speculative_train_enabled = false` by default until `SpawnGate` per-branch subprocess pacing at 50–100 branches is reduced and owner approval is granted)
- **Default Flag Posture:** `speculative_train_enabled = false` in both `ToolConfig::default()` (`tools.json`) and `LandQueueConfig::default()`
- **Implementation Surface:** `src-tauri/src/tool_config.rs`, `src/lib/tools/externalTools.ts`, `src-tauri/src/ci_local.rs`, `src-tauri/src/engine/land_queue.rs`, `src-tauri/src/engine/merge_tree.rs`, `src-tauri/src/engine/git_cli.rs`, `src-tauri/src/engine/process/gate.rs`, `src-tauri/src/engine/process/mod.rs`, `src-tauri/examples/waylode-speculative-train-bench.rs`

## 1. Problem Statement

Production callers of Waylode's `LandQueue` (`commands/worktrees.rs`, `commands/conflict.rs`, `mcp/mod.rs`) previously shared three structural gaps:

1. **Unreachable speculative merge train:** `LandQueueRegistry::global()` initialized a static `OnceLock` with `LandQueueConfig::default()`, locking production callers to `speculative_train_enabled = false` with no host (`tools.json` / IPC) or repository (`.waylode/ci.toml`) configuration surface.
2. **Load-governor bypass in `can_parallel_bisect()`:** `can_parallel_bisect()` checked `scratch_pool_capacity`, `available_parallelism()`, and `parallel_bisect_min_free_bytes`, but never queried host load shedding (`sysload::shed()` via `engine::process::is_shedding()`). Default-on `speculative_lookahead` (`arm_speculation`, `maybe_spawn_speculative_worker`) and all five `parallel_bisect_halves` call sites continued spawning concurrent scratch worktrees under host CPU or memory pressure.
3. **Premature main-ODB migration during speculation:** `run_speculative_prefix()` and `run_speculative_slot()` called `attempt.quarantine.pack_and_migrate()` before the front batch finished verification or landed. If the front batch failed or the target ref moved unexpectedly, speculative commits and trees remained orphaned in `<common>/objects/pack/`.

## 2. Falsifiable Hypothesis and Pre-Registered Refutation Criteria

### Hypothesis

Wiring opt-in speculative train configuration (`speculative_train_enabled`, `speculative_train_depth`, `speculative_lookahead`) through `ToolConfig` (`tools.json` + IPC) and trusted `.waylode/ci.toml`, gating `can_parallel_bisect()` on host load shedding, and deferring `pack_and_migrate()` until promotion/commit will:

1. Reduce wall-clock time to a merged result beyond the interleaved measurement noise floor at 10, 50, and 100 concurrent branches when opted in, compared against the linear landing baseline (`speculative_train_enabled = false`).
2. Spawn zero concurrent scratch verifications while `sysload::shed()` reports `background` or `reactive` shedding active.
3. Write zero speculative Git objects into `<common>/objects/pack/` before the front batch commits cleanly, leaving zero orphan objects when a speculative lookahead or train slot is invalidated.

### Pre-Registered Refutation Conditions

| Criterion | Pass Threshold | Refutation Condition (`drop` / `iterate`) |
| --- | --- | --- |
| Latency reduction vs linear baseline (`10, 50, 100` branches) | Min-of-N delta strictly greater than baseline noise floor (IQR / spread) at all three scales | No improvement above noise floor, or speedup compressed below practical threshold at high concurrency |
| Host resource footprint (CPU, Peak RSS, ODB disk) | Speculative CPU, RSS, and ODB bytes `<= 1.10x` baseline with zero lost/conflicted work | Higher local CPU, memory, or ODB disk footprint than baseline |
| Load-governor enforcement | `can_parallel_bisect() == false` and `effective_speculative_depth() == 1` whenever `shed.background \|\| shed.reactive`; zero concurrent scratch workers spawned | Any parallel bisection or speculative worker spawns under active shedding |
| Quarantine isolation | Zero pack files added to `<common>/objects/pack/` and speculative commit absent from main ODB on invalidation/cancellation | Any object migrated into `<common>/objects/` before front batch commits |
| Default posture & fail-closed config | `speculative_train_enabled = false` by default; untrusted repos and malformed `[land_queue]` / `tools.json` entries fail closed without breaking sibling settings | Prototype enabled by default, or untrusted/malformed config enables speculation |

## 3. Architecture Summary

- **Host Settings & IPC (`src-tauri/src/tool_config.rs`, `src/lib/tools/externalTools.ts`):** Added leniently deserialized `LandQueueSettings` (`speculative_train_enabled: bool = false`, `speculative_train_depth: usize = 2` clamped to `1..=4`, `speculative_lookahead: bool = true`, plus `extra` map for forward compatibility) to `ToolConfig`, sanitized on save, exposed via `ToolConfigView`, `cmd_tool_config_get`, and `cmd_tool_config_save`.
- **Declarative Repo Config (`src-tauri/src/ci_local.rs`):** Extended `DeclarativeLandQueueConfig` and `parse_declarative_ci_toml` `[land_queue]` with `speculative_train_enabled`, `speculative_train_depth` (strictly validated `1..=4`), and `speculative_lookahead`. `load_declarative_ci_config` continues to enforce `repository_trust::require(repo_root)?`.
- **Live Per-`(repo, target_branch)` Resolution (`src-tauri/src/engine/land_queue.rs`):** `LandQueueRegistry::global()` sets `use_runtime_config = true` so `resolve_speculative_settings(repo, target_branch)` reads live `tool_config::land_queue()` and applies trusted `.waylode/ci.toml` overrides without process restart, failing closed (`speculative_train_enabled = false`, `speculative_train_depth = 1`, `speculative_lookahead = false`) if `.waylode/ci.toml` exists in an untrusted repo or fails to parse.
- **Load Governor Gating (`src-tauri/src/engine/process/gate.rs`, `src-tauri/src/engine/land_queue.rs`):** Added `engine::process::is_shedding()` (preserving single-ownership of `sysload::shed()` in the spawn gate, verified by `tests/governor_sites.rs`) and gated `can_parallel_bisect()` on `!self.is_shedding()`, protecting `arm_speculation`, `maybe_spawn_speculative_worker`, and all five `parallel_bisect_halves` call sites.
- **Strict Quarantine Isolation (`src-tauri/src/engine/merge_tree.rs`, `src-tauri/src/engine/git_cli.rs`, `src-tauri/src/engine/land_queue.rs`):** Added `GIT_ALTERNATE_OBJECT_DIRECTORIES` support to scratch worktree verification and `pre_resolve_affected_manifest`. Removed `pack_and_migrate()` from `run_speculative_prefix()` entirely (lookahead only populates the tree-verification cache) and deferred `pack_and_migrate()` in `run_speculative_slot()` into `execute_speculative_or_rebuild()` right before `publish_attempt()` after `tip_matches` is confirmed. Pooled scratch worktrees reset `HEAD` back to the repository's real `HEAD` after alternate-backed verification so dropping the quarantine directory never leaves a dangling `HEAD`.

## 4. Reproducible Benchmark Results

### Methodology

Executed via the headless standalone harness (`src-tauri/examples/waylode-speculative-train-bench.rs`) in isolated per-trial child processes (each with a fresh `XDG_CONFIG_HOME`, fresh `SpawnGate` bucket, and isolated temporary Git repository) with interleaved execution order (`Base -> Spec`, `Spec -> Base`, ...) across **10, 50, and 100 concurrent disjoint branches**, fixed batch caps (`5`, `16`, `25` with `target_latency = 0` so AIMD batch-size collapse cannot bias either mode), and a `500 ms` per-batch verification step (`make verify`):

```bash
cargo run --manifest-path src-tauri/Cargo.toml --no-default-features \
  --example waylode-speculative-train-bench -- --runs 5 --verify-ms 500 --format markdown
```

*(50-branch and 100-branch trials were collected via the identical `--single-trial <branches> <0|1> 500` subprocess entry point in interleaved pairs because `SpawnGate` paces 50- and 100-branch runs to ~72 s and ~153 s per trial.)*

### Timer Noise Floor (`n = 25` samples)

- Min: **`0.000060 ms`** (`60 ns`)
- Median: **`0.000060 ms`** (`60 ns`)
- IQR (`Q3 - Q1`): **`0.000002 ms`** (`2 ns`)
- Max: `0.000440 ms`

### Interleaved Benchmark Table (unoptimized dev build, Linux x86_64, `verify_ms = 500`, production `SpawnGate` active)

| Branches | Rounds (N) | Batch Cap | Baseline Min (ms) | Baseline Median (ms) | Baseline Noise (IQR / Spread) | Spec Train Min (ms) | Spec Train Median (ms) | Speedup (Min) | Delta vs Noise | Train Hits | Invalidations | Lost/Conflicted | Baseline CPU (ms) | Spec CPU (ms) | Peak RSS (MiB) | Baseline ODB (KiB) | Spec ODB (KiB) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 5 | 5 | 2,445.8 | 2,450.8 | 7.5 ms (IQR) | **1,681.3** | 1,714.2 | **1.45x** | -764.5 ms (**101.9x** noise) | 5 | 0 | 0 | 1,436.9 | 1,423.9 | 40.0 | 10.1 | 9.7 |
| 50 | 3 | 16 | 72,882.3 | 72,894.3 | 49.4 ms (spread) | **71,656.4** | 71,662.9 | **1.017x** | -1,225.9 ms (**24.8x** noise) | 18 | 0 | 0 | 5,954.9 | 5,945.8 | 40.6 | 42.3 | 41.2 |
| 100 | 2 | 25 | 154,141.1 | 154,148.8 | 15.4 ms (spread) | **152,917.7** | 152,918.2 | **1.008x** | -1,223.4 ms (**79.4x** noise) | 50 | 0 | 0 | 11,399.1 | 11,390.8 | 40.6 | 76.4 | 75.3 |

### Raw Interleaved Samples

- **10 branches (`n = 5`):** Base min `2445.8 ms`, median `2450.8 ms`, IQR `7.5 ms`; Spec min `1681.3 ms`, median `1714.2 ms`.
- **50 branches (`n = 3`, interleaved `B/S`, `S/B`, `B/S`):**
  - Baseline: `72931.7 ms`, `72894.3 ms`, `72882.3 ms`
  - Spec Train: `71656.4 ms`, `71662.9 ms`, `71665.7 ms`
- **100 branches (`n = 2`, interleaved `B/S`, `S/B`):**
  - Baseline: `154156.5 ms`, `154141.1 ms`
  - Spec Train: `152917.7 ms`, `152918.8 ms`

### Evaluation Against Refutation Criteria

1. **Latency reduction above noise floor (`10, 50, 100` branches):** **PASS (with scale caveat)** — Speculative train reduces time to a merged result well beyond measurement noise at all three scales (`-764.5 ms` / `1.45x` at 10 branches; `-1,225.9 ms` / `1.017x` at 50 branches; `-1,223.4 ms` / `1.008x` at 100 branches). However, at 50 and 100 branches, total wall-clock time is ~90% dominated by `SpawnGate`'s shared cross-process token bucket (burst 192 tokens) pacing per-branch `git` subprocesses (`plan_remaining_lanes`, `rev-parse`, `merge-tree`, `commit-tree`), which caps the relative speedup on short 500 ms test suites to ~1–2%.
2. **Host resource footprint & correctness:** **PASS** — Zero lost or conflicted branches (`10/10`, `50/50`, `100/100` landed), zero train invalidations, virtually identical CPU time (`1,423.9` vs `1,436.9 ms`; `5,945.8` vs `5,954.9 ms`; `11,390.8` vs `11,399.1 ms`), flat peak RSS (`40.0–40.6 MiB`), and slightly smaller final ODB footprint (`9.7` vs `10.1 KiB`; `41.2` vs `42.3 KiB`; `75.3` vs `76.4 KiB`).
3. **Load-governor gating:** **PASS** — Verified by `can_parallel_bisect_gates_on_sysload_shed_and_blocks_concurrent_scratch_workers` and `tests/governor_sites.rs` (11/11 passing).
4. **Quarantine isolation:** **PASS** — Verified by `discarded_speculative_lookahead_and_train_write_zero_objects_to_main_odb` (both lookahead and train slot invalidation leave zero new packs in `<common>/objects/pack/` and zero speculative commits in the main ODB).
5. **Default flag posture & fail-closed config:** **PASS** — Verified by `land_queue_settings_default_lenient_clamped_and_round_trip`, `declarative_land_queue_parses_speculative_settings_and_fails_closed_on_invalid_or_untrusted`, and `global_land_queue_resolves_tool_config_and_ci_toml_and_fails_closed_when_untrusted`.

## 5. Decision: `iterate`

We record an explicit **`iterate`** decision and keep `speculative_train_enabled = false` by default:

- **Why ship the plumbing, governor, and quarantine fixes now:** Config wiring, `can_parallel_bisect()` shedding enforcement, and deferred `pack_and_migrate()` quarantine isolation are unconditional correctness and safety improvements with zero regressions, and give operators a clean opt-in path (`tools.json` / IPC or trusted `.waylode/ci.toml`) that already delivers a **1.45x** speedup at 10 branches and saves >1.2 s of verification overlap at 50–100 branches with zero resource penalty.
- **Why `iterate` before default-on `adopt`:**
  1. **Subprocess amortization at 50–100 branches:** At 50 and 100 concurrent branches, `LandQueue` exhausts `SpawnGate`'s 192-token burst on per-branch `git` subprocesses (`rev-parse`, `diff`, `commit-tree`), turning a ~4–6 s landing workload into 72–153 s of token-bucket pacing. Moving branch planning and plumbing to `gix` or batched `git cat-file --batch` / `git merge-tree --stdin` will unlock the full speculative pipelining speedup at 50–100 branches.
  2. **Longer-suite & contended-queue field trials:** Validate speculative invalidation overhead under real multi-second CI test suites (5–30 s) and contended branch mixes (`10–30%` conflict/failure rate) in opt-in repositories before proposing a default-on flip for owner approval.

## 6. Follow-Up Iteration: Verified Slot Chaining & In-Process `gix` Reads

Following the Study 009 `iterate` decision, we resolved the two speculative slot-scheduling bugs and moved the remaining per-branch read-only Git checks in `LandQueue` onto the in-process `gix` layer (`QuarantineGix` / `gix_pool`), while keeping `SpawnGate` (`SPAWN_BURST = 192`, `SPAWN_PER_SEC = 8`) and the default opt-in posture (`speculative_train_enabled = false`) unchanged:

- **Deferred successor spawning:** `run_speculative_slot_in_pipeline` now publishes `candidate_chain` and calls `SpeculativeTrainPipeline::try_spawn_successor_shared` only after scratch verification and `decide_land` succeed, so slots failing with `check_failed` or `resolution_not_verified` spawn zero doomed successor slots.
- **Guarded tail top-up:** `promote_head_or_invalidate` and `try_top_up_from_tail` skip tail top-up whenever a promoted head is `SpeculativePrepOutcome::NeedsFullExecution`, preventing doomed top-up spawns before `execute_speculative_or_rebuild` calls `abort_and_drain`.
- **In-process `gix` reads with `has_quarantine_gix_blockers` fallback:** `read_target_tip`, `read_commit_tree_oid`, `check_already_landed` (`is_ancestor_or_skip_missing` and `find_revert_of`), `query_branch_impact_devmap` (three-dot tree diff), and proposal ref probes (`deliver_batch_outcomes` / `has_any_proposals_for_branch` / `read_exact_proposal_ref`) now run in-process via `gix` and fall back cleanly to `git` subprocesses whenever `has_quarantine_gix_blockers` detects unsupported repository formats (e.g. SHA-256, shallow, grafts, replace refs, or divergent `GIT_*` env vars).

### Reproducible Follow-Up Benchmark Results (`n = 5` interleaved rounds, `verify_ms = 500`, production `SpawnGate` active)

```bash
WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1 cargo run --manifest-path src-tauri/Cargo.toml \
  --no-default-features --features research-speculative-train \
  --example waylode-speculative-train-bench -- --runs 5 --verify-ms 500 --branches 10,50,100 --format markdown
```

- **Timer noise floor (`n = 25` samples):** min `0.000061 ms`, median `0.000062 ms`, IQR `0.000000 ms`, max `0.000524 ms`.

| Branches | Rounds (N) | Batch Cap | Baseline Min (ms) | Baseline Median (ms) | Baseline IQR (ms) | Spec Train Min (ms) | Spec Train Median (ms) | Speedup (Min) | Delta vs IQR | Train Hits | Invalidations | Lost/Conflicted | Baseline CPU (ms) | Spec CPU (ms) | Peak RSS (MiB) | Baseline ODB (KiB) | Spec ODB (KiB) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 5 | 5 | 1,719.5 | 1,727.6 | 302.1 | **1,005.9** | 1,015.7 | **1.71x** | -713.6 ms (**2.4x** IQR, yes) | 5 | 0 | 0 | 704.4 | 668.4 | 30.3 | 10.1 | 9.7 |
| 50 | 5 | 16 | 3,509.9 | 3,525.3 | 26.7 | **2,508.1** | 2,522.8 | **1.40x** | -1,001.9 ms (**37.5x** IQR, yes) | 34 | 0 | 0 | 1,514.4 | 1,444.1 | 31.9 | 42.2 | 40.7 |
| 100 | 5 | 25 | 3,751.7 | 3,814.8 | 40.1 | **2,726.9** | 2,763.3 | **1.38x** | -1,024.8 ms (**25.6x** IQR, yes) | 75 | 0 | 0 | 1,768.8 | 1,727.6 | 31.9 | 76.4 | 74.8 |

- **Result:** All three scales stay well inside `SpawnGate`'s 192-token burst (eliminating the ~90% pacing overhead at 50–100 branches, reducing 100-branch speculative wall time from `152.9 s` to `2.73 s`), achieve clear speedup strictly above the interleaved noise floor (`1.71x`, `1.40x`, `1.38x`), improve the 10-branch baseline (`1,005.9 ms` min / `1,015.7 ms` median vs `1,681.3 ms` / `1,714.2 ms`), and keep CPU (`0.95x–0.98x`), peak RSS (`30.3–31.9 MiB`), and ODB disk (`0.96x–0.98x`) strictly below the `1.10x` guardrail with zero lost/conflicted branches. Default posture remains `speculative_train_enabled = false` pending owner approval.

