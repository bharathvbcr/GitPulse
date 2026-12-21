# Study 010: Task-Aware Routing and Adaptive Fan-Out

- **Status:** Complete
- **Decision:** **`iterate`** (keep behind double-gated `research-task-routing` + `WAYLODE_RESEARCH_TASK_ROUTING=1` for opt-in campaign and race trials before enabling by default)
- **Feature Gate:** Cargo feature `research-task-routing` (disabled in `default = ["gui"]` and `--no-default-features`) + runtime environment guard `WAYLODE_RESEARCH_TASK_ROUTING=1`
- **Prototype Surface:** `src-tauri/src/engine/research_task_routing/`, `src-tauri/src/campaigns/dag.rs`, `src-tauri/src/engine/best_of_n.rs`, `src-tauri/src/engine/agent_bus.rs`, `src-tauri/examples/waylode-task-routing.rs`, `src-tauri/tests/research_task_routing.rs`

## 1. Problem Statement

Waylode's campaign and race orchestrators currently schedule parallel agent work without blast-radius awareness or complexity-adaptive fan-out:

1. **Static FIFO campaign scheduling:** `CampaignDagSupervisor::ready_nodes` (`src-tauri/src/campaigns/dag.rs:L464-L494`) emits pending nodes strictly in static declaration order up to `max_concurrency`, launching mutually conflicting `Author` nodes concurrently even when disjoint cohorts are available.
2. **Static fan-out caps:** `BestOfNCoordinator::create_race` (`src-tauri/src/engine/best_of_n.rs:L590-L615`) spawns a fixed caller-supplied slice of 2..=8 candidates without complexity-based sizing, and `agent_bus` (`src-tauri/src/engine/agent_bus.rs:L5778-L5790`) broadcasts `provider:<name>` up to a static `MAX_FANOUT_TARGETS = 32` cap.

## 2. Falsifiable Hypothesis and Pre-Registered Refutation Criteria

### Hypothesis

Partitioning `CampaignDagSupervisor` ready nodes into non-overlapping predicted DevMap blast-radius cohorts so disjoint cohorts launch first and conflicting authors serialize cleanly—paired with deterministic local-metric complexity fan-out caps in `BestOfNCoordinator` and `agent_bus`—will reduce conflicting concurrent work by at least 20% over static FIFO without adding more than 10% total time to merge at 10, 50, and 100 branches.

### Pre-Registered Refutation Thresholds

*Locked prior to prototype implementation; thresholds are never edited after benchmark runs begin.*

| Criterion | Pass Threshold | Refutation Condition (`drop` / redesign) |
| --- | --- | --- |
| Conflicting-work reduction over static FIFO | `>= 20.0%` | `< 20.0%` reduction in conflicting concurrent work |
| Total time-to-merge overhead vs static FIFO (10, 50, 100 branches) | `<= +10.0%` | `> +10.0%` total time-to-merge overhead at any scale |
| Local-first determinism & zero API spend | 100% deterministic (`BTreeMap`/`BTreeSet`), zero paid LLM/API calls | Any non-deterministic ordering or external API dependency |
| Build & safety contract | Off in default `gui` and `--no-default-features`, zero `Cargo.lock` diff, fail-closed without `WAYLODE_RESEARCH_TASK_ROUTING=1`, `headless-build-contract.test.ts` green | Any build-contract failure, new crate dependency, or fail-open env guard |

## 3. Prototype Architecture and Guardrails

- **Double-Gating:** All blast-radius cohort scheduling and adaptive fan-out code compiles only under `--features research-task-routing` (disabled in `default = ["gui"]` and `--no-default-features`, zero new crates in `Cargo.lock`) and refuses execution at runtime unless `WAYLODE_RESEARCH_TASK_ROUTING=1` is set (`require_runtime_flag`).
- **Blast-Radius Cohort Partitioning (`dag_partition.rs`, `campaigns/dag.rs`):** `CampaignDagSupervisor::ready_nodes_blast_radius_aware` predicts each running and pending node's write footprint (`scope_paths`, `dir_prefixes`, and optional bounded k-hop DevMap CSR expansion). Read-only `Verifier` nodes never block; `Author` nodes are greedily packed into conflict-free waves ordered deterministically by `(blast_weight, node_id)` so disjoint cohorts launch first and conflicting authors serialize across subsequent waves.
- **Deterministic Local-Metric Fan-Out (`fanout.rs`, `best_of_n.rs`, `agent_bus.rs`):** `score_complexity` derives a repeatable 0..=100 score and tier (`Low`, `Medium`, `High`, `Critical`) strictly from local repository signals (touched files, distinct modules, CSR blast-radius nodes, churn, prompt length) with zero paid LLM or external API calls. `BestOfNCoordinator::create_race_with_adaptive_fanout` right-sizes candidate count within `2..=8`, and `agent_bus::resolve_provider_class_adaptive` caps `provider:<name>` fan-out (`1`, `2`, `4`, or `8`, bounded by `MAX_FANOUT_TARGETS = 32`).

## 4. Reproducible Benchmark Results

### Methodology

Executed via the standalone headless CLI harness with interleaved min-of-5 runs across **10, 50, and 100 concurrent Git branches** (`max_concurrency` = 4, 8, and 10) in isolated temporary repositories (zero mutations to `/app/GitPulse`), comparing static FIFO scheduling against blast-radius-aware cohort partitioning on clustered sprint DAGs (40% hotspot-contended tasks + 60% disjoint-module tasks):

```bash
WAYLODE_RESEARCH_TASK_ROUTING=1 cargo run --manifest-path src-tauri/Cargo.toml \
  --no-default-features --features research-task-routing \
  --example waylode-task-routing -- --runs 5 --format markdown
```

### Timing Noise Floor (`n = 5` runs)

- Median: **`0.000029 ms`** (`29 ns`)
- IQR (`Q3 - Q1`): **`0.000014 ms`** (`14 ns`)
- Min / Max: `0.000029 ms` / `0.003584 ms`

### Interleaved Min-of-5 Benchmark Table (unoptimized dev build, Linux x86_64)

| Branches | Concurrency | FIFO Conflicts | Routed Conflicts | Conflict Reduction | FIFO TTM (units) | Routed TTM (units) | TTM Delta | FIFO Median (ms) | Routed Min (ms) | Routed Median (ms) | Routed IQR (ms) | CPU Delta (ms) | Peak RSS (MiB) | Disk Delta (KiB) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 4 | 2 | **0** | **100.0%** | 4.0 | **3.0** | **-25.0%** | 0.051 | 0.135 | **0.148** | 0.031 | 1.10 | 120.5 | 0.0 |
| 50 | 8 | 10 | **0** | **100.0%** | 12.0 | **7.0** | **-41.7%** | 0.445 | 3.001 | **3.028** | 0.040 | 17.49 | 120.5 | 0.0 |
| 100 | 10 | 20 | **0** | **100.0%** | 20.0 | **10.0** | **-50.0%** | 1.134 | 15.670 | **15.834** | 0.225 | 84.91 | 120.5 | 0.0 |

### Evaluation Against Pre-Registered Refutation Criteria

1. **Conflicting-work reduction (`>= 20.0%`):** **PASS** — **`100.0%`** reduction in concurrent conflicting author launches (`2 -> 0` at 10 branches, `10 -> 0` at 50 branches, `20 -> 0` at 100 branches).
2. **Total time-to-merge overhead (`<= +10.0%`):** **PASS** — instead of adding overhead, blast-radius cohort packing **reduced** total time to merge by **`-25.0%`** (10 branches), **`-41.7%`** (50 branches), and **`-50.0%`** (100 branches) by avoiding merge-rework stalls while keeping worker slots full with disjoint cohorts.
3. **Local-first determinism & zero API spend:** **PASS** — 100% deterministic `BTreeMap`/`BTreeSet` scheduling and complexity scoring (`0.148–15.834 ms` total campaign scheduling time across all waves, `0.0 KiB` disk delta, zero external network or LLM calls).
4. **Build & safety contract:** **PASS** — `git diff src-tauri/Cargo.lock` is empty; fail-closed exit code `2` when `WAYLODE_RESEARCH_TASK_ROUTING` is unset; default and `--no-default-features` builds compile with zero prototype symbols; zero working-tree or Git ref mutations.

## 5. Decision: `iterate`

We record an explicit **`iterate`** decision for the Study 010 research prototype:

- **Why not `drop`:** Every pre-registered refutation threshold passed with large margin (`100.0%` conflicting-work reduction vs `20.0%` floor; `-25.0%` to `-50.0%` time-to-merge improvement vs `+10.0%` overhead ceiling; `0.15–15.8 ms` scheduling latency; zero external API spend and zero disk overhead).
- **Why `iterate` before default-on production `adopt`:**
  1. **Live campaign & race calibration:** Run opt-in multi-agent campaigns under `WAYLODE_RESEARCH_TASK_ROUTING=1` to validate complexity-tier thresholds (`Low`/`Medium`/`High`/`Critical`) against real merge-conflict rates and pass@k outcomes in `BestOfNCoordinator`.
  2. **Starvation-free aging:** Add a deterministic wait-wave aging boost for large-blast-radius `Author` nodes so a high-fan-in refactor is guaranteed not to starve behind a continuous stream of small disjoint tasks in long-running dynamic queues.
