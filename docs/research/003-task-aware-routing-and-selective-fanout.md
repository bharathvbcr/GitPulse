# Study 003: Feature-Gated Verifier Cascade and DevMap Fan-Out Gate in Waylode

- **Status**: Prototype complete (offline replay validated; live-API paired run pending)
- **Decision**: **ITERATE** (advance to live-API paired evaluation on `manvibench`; do **not** hand over to production `AgentDefaults`, `CampaignNode`, or `BestOfNCoordinator` yet)
- **Feature gate**: `research-task-router` (excluded from `default = ["gui"]`, zero new Cargo dependencies)
- **Runtime gate**: `WAYLODE_RESEARCH_TASK_ROUTER=1` (unset or `0` disables all routing logic)

---

## 1. Pre-Registered Hypothesis and Success Criteria

### Problem Statement
Production Waylode selects coding models from static per-launcher defaults (`src-tauri/src/tool_config.rs`) and runs Best-of-N fan-out only when users manually configure 2–8 lanes (`src-tauri/src/engine/best_of_n.rs`). Pre-dispatch DevMap structural blast analysis (`src-tauri/src/codeintel/blast.rs`) and local verification verdicts (`src-tauri/src/ci_local.rs`) are not used to route models or adapt fan-out width.

### Hypothesis
Combining pre-dispatch DevMap structural blast features (`files`, `modules`, `affected_tests`, `complete`, and `scope.refusals`) with a cheap-first `ci_local` verifier-gated cascade and selective `N=1` versus `N=2..3` Best-of-N fan-out will:

1. **Cut median token spend by >= 30%** relative to both `always-frontier` and `uniform-best-of-n` (`N=2`) baselines across at least 20 real repository tasks with `n >= 3` repeats per task.
2. **Keep paired solve rate within 2 percentage points** of `always-frontier`, with paired bootstrap 95% confidence intervals clearing the identical-repeat noise floor in `Manvi/bench/compare.py --fail-on-noise-floor`.
3. **Add <= 15% median wall-clock overhead** versus direct frontier dispatch.

### Refutation Criteria (Enforced Before Any Product Handover)
Drop or pivot the router before promoting anything into production Waylode if **any** of the following holds on live paired runs:

- Paired bootstrap 95% confidence intervals fail `Manvi/bench/compare.py --fail-on-noise-floor` (insufficient repeats, zero-variance repeats, or control-arm DevMap contamination).
- Paired solve rate drops by more than 2.0 percentage points below `always-frontier`.
- Median wall-clock overhead exceeds +15% relative to direct `always-frontier` dispatch.
- Median token spend reduction falls below 30% relative to `always-frontier` or `uniform-best-of-n` (`N=2`).

---

## 2. Prototype Architecture and Guardrails

All prototype code lives under `src-tauri/src/research_task_router/` and is double-gated:

- **Compile-time gate**: `#[cfg(feature = "research-task-router")]` in `src-tauri/src/lib.rs`, with `research-task-router = []` in `src-tauri/Cargo.toml` (excluded from `default = ["gui"]`, zero new crates). Default `cargo check` and `cargo check --no-default-features` compile zero symbols from `research_task_router`.
- **Runtime gate**: `WAYLODE_RESEARCH_TASK_ROUTER=1` checked in `research_task_router::is_runtime_enabled()`. Any other value (unset, `""`, `"0"`) bypasses DevMap extraction and returns baseline frontier `N=1`.
- **Pre-dispatch structural extraction** (`features.rs`): Calls `codeintel::blast::blast_report(repo_path, None, Some(target), depth)` for each task target path and aggregates unique `files`, `modules`, `affected_tests`, `complete`, `unattributed_count`, and `scope.refusals`.
- **Deterministic routing policy** (`policy.rs`):
  - **Fail-safe fallback**: If DevMap is missing, stale, `complete == false`, or `scope.refusals` is non-empty, fail safe to baseline `Frontier` (`N=1`) rather than under-routing risky edits.
  - **Low-blast, test-covered** (`files <= 3`, `modules <= 1`, `affected_tests >= 1`): Route to `Cheap` (`N=1`) with `allow_verifier_escalation = true`.
  - **High-blast cross-module** (`files >= 8` or `modules >= 3`): Route to `Frontier` selective Best-of-N (`N=2`, widening to `N=3` when `files >= 12` or `modules >= 4`), generating `BestOfNCandidateSpec` lanes compatible with `engine::best_of_n`.
  - **Medium-blast or untested** (`affected_tests == 0`): Route directly to `Frontier` (`N=1`).
- **Single-step verifier cascade** (`cascade.rs`): Capped at `MAX_ESCALATION_STEPS = 1`. When a cheap `N=1` probe passes `ci_local`, execution completes with zero frontier spend. When it fails `ci_local`, it escalates **at most once** to `Frontier` (`N=1`), bounding worst-case task cost to `cheap_probe + frontier`. Selective Best-of-N lanes are scored via `engine::best_of_n::score_candidate`.
- **Zero production mutation**: `tool_config.rs` (`AgentDefaults`), `campaigns/dag.rs` (`CampaignNode`), `engine/best_of_n.rs` (`BestOfNCoordinator`), and Svelte UI components (`CampaignsMatrixPanel.svelte`) are completely untouched.

---

## 3. Literature Grounding

| Citation | Key Finding Relevant to Study 003 |
| --- | --- |
| **FrugalGPT** — Chen, Zaharia, Zou (2023), [arXiv:2305.05176](https://arxiv.org/abs/2305.05176) | Formalizes cheap-first LLM cascades with stopping criteria for large cost reductions at matched accuracy. |
| **AutoMix** — Aggarwal, Madaan, et al. (2023 / NeurIPS 2024), [arXiv:2310.12963](https://arxiv.org/abs/2310.12963) | Demonstrates self-verification-gated escalation from small to large models; motivates our `ci_local`-gated escalation step. |
| **RouterBench** — Hu, et al. (2024), [arXiv:2403.12031](https://arxiv.org/abs/2403.12031) | Establishes cost-quality frontier evaluation across static and dynamic routing baselines. |
| **Hybrid LLM** — Ding, et al. (2024), [arXiv:2404.14618](https://arxiv.org/abs/2404.14618) | Formalizes quality-aware routing between small and large models under latency/cost budgets. |
| **RouteLLM** — Ong, Almahairi, Wu, et al. (2024), [arXiv:2406.18665](https://arxiv.org/abs/2406.18665) | Reports >2x cost reduction without quality loss via task-aware routing across strong/weak model pairs. |
| **Large Language Monkeys** — Brown, Juravsky, Ehrlich, et al. (2024), [arXiv:2407.21787](https://arxiv.org/abs/2407.21787) | Shows repeated sampling with automatic verifiers scales SWE-bench Lite coverage log-linearly (15.9% at 1 sample to 56% at 250 samples). |
| **Scaling LLM Test-Time Compute Optimally** — Snell, Lee, Xu, Kumar (2024), [arXiv:2408.03314](https://arxiv.org/abs/2408.03314) | Shows difficulty-adaptive test-time compute improves efficiency by >4x over uniform Best-of-N. |
| **ARIA** — Sowietzki, Holter, Metz, et al. (2026), [arXiv:2610.13870](https://arxiv.org/abs/2610.13870) | Recovers 44%–81% of the executor-advisor gap at under 50% advisor cost. |
| **Read-Only Delegation** — Saad, et al. (2026), [arXiv:2612.02273](https://arxiv.org/abs/2612.02273) | Cuts median cost by 13.0%–13.6% on issue resolution and 44.8%–82.6% on code review via cheap delegation. |
| **TokenSpend** — Alfares, et al. (2026), [arXiv:2612.09187](https://arxiv.org/abs/2612.09187) | Predicts resolution probability and token spend across 484 SWE-bench Verified tasks and 34 models (16.6% mean regret vs 32.0% random). |
| **Structure-Aware Uncertainty for Agentic Routing** — Jia, Noei, Zou (2026), [arXiv:2612.22031](https://arxiv.org/abs/2612.22031) | Routes the riskiest 10%–25% of edits using structural signals to recover 53.2%–65.9% of pass-rate gaps at 5.7%–6.6% of cloud-only tokens. |
| **PRICE** — Wang, Zhu, Hu (2026), [arXiv:2612.23018](https://arxiv.org/abs/2612.23018) | Adapts rollout count under token budgets to match fixed Best-of-N accuracy with 2.8x–3.5x fewer tokens. |

---

## 4. Paired Benchmark Evaluation (Offline Replay Harness)

### Experimental Setup
- **Tasks**: 21 real `manvibench` tasks (`Manvi/bench/tasks/*` + `Manvi/bench/tasks-devmap/*`: `ast_transformer`, `binsearch`, `cache_invalidation_dist`, `classfix`, `concurrency_race`, `cryptic`, `envbuild`, `globmatch`, `intervals`, `json_patch`, `multifile`, `navigate`, `nfa_match`, `ot_transform`, `parser`, `perf`, `pratt_parse`, `state_machine_fuzz`, `ttlcache`, `ext-go-semver`, `ext-py-urlnorm`).
- **Repeats**: `n = 5` repeats per task (105 paired episodes per arm; shared per-repeat seeds `1000..1004`).
- **Baselines**:
  1. `always-cheap`: `N=1` cheap tier, no escalation.
  2. `always-frontier`: `N=1` frontier tier.
  3. `uniform-best-of-n`: `N=2` frontier tier on every task.
  4. `manvi-static`: Models `Manvi/manvi/agents/route.go` (every write-capable sub-agent routed to `TierHeavy`) plus `Manvi/manvi/agent/effort.go` (reactive reasoning effort overhead on refusal-prone tasks).
  5. `verifier-cascade-router`: Study 003 prototype (14 localized test-covered tasks -> cheap `N=1` + 1-step `ci_local` cascade; 5 medium/untested/incomplete tasks -> frontier `N=1`, including 5 fail-safe episodes on `state_machine_fuzz`; 2 high-blast cross-module tasks -> selective Best-of-N `N=2`).
- **Execution mode**: Deterministic offline replay emitted by `cargo run --no-default-features --features research-task-router --example research_task_router_bench -- /tmp/study003_results` and validated by `MH_RESULTS=/tmp/study003_results python3 /app/Manvi/bench/compare.py --fail-on-noise-floor --json-out /tmp/study003_report.json`.

### Per-Arm Aggregate Results (21 Tasks x 5 Repeats = 105 Episodes / Arm)

| Arm | Pass Rate | Median Tokens | Total Tokens | Median Wall (s) | Total Cost (USD) | Escalations | Selective BoN Episodes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `always-cheap` | 59.05% (62/105) | 6,547 | 786,291 | 18.72s | $0.94 | 0 | 0 |
| `always-frontier` | 89.52% (94/105) | 24,623 | 2,856,165 | 36.48s | $63.82 | 0 | 0 |
| `uniform-best-of-n` (`N=2`) | 99.05% (104/105) | 48,073 | 5,673,538 | 37.80s | $126.77 | 0 | 105 |
| `manvi-static` | 89.52% (94/105) | 28,482 | 3,439,336 | 43.70s | $76.98 | 0 | 0 |
| **`verifier-cascade-router`** | **93.33% (98/105)** | **7,153** | **2,398,954** | **20.57s** | **$44.94** | **11** | **10** |

### Paired Bootstrap 95% CIs & `Manvi/bench/compare.py --fail-on-noise-floor` Results

All four paired comparisons exited `0` with **zero cell-assembly conflicts**, `control_arm_contaminated = false` (0 DevMap calls on control arms, 120 calls across 105/105 episodes on treatment), and `degenerate_metrics = {}`:

| Paired Comparison (`on` = Router vs `off` = Baseline) | `n` | Δ Pass Rate [95% CI] | Tokens `on/off` [95% CI] | Wall-Clock `on/off` [95% CI] | Cost `on/off` [95% CI] | Noise-Floor Gate |
| --- | ---: | --- | --- | --- | --- | --- |
| `router` vs `always-frontier` | 5 | `+0.038 [+0.019, +0.048]` (+3.8pp) | `0.840x [0.814, 0.864]` (-70.9% median) | `0.838x [0.805, 0.869]` (-43.6% median) | `0.704x [0.678, 0.729]` | **PASS** |
| `router` vs `uniform-best-of-n` | 5 | `-0.057 [-0.086, -0.029]` (-5.7pp) | `0.423x [0.410, 0.436]` (-85.1% median) | `0.811x [0.776, 0.844]` (-45.6% median) | `0.354x [0.342, 0.368]` | **PASS** |
| `router` vs `manvi-static` | 5 | `+0.038 [+0.019, +0.048]` (+3.8pp) | `0.698x [0.679, 0.715]` (-74.9% median) | `0.718x [0.691, 0.749]` (-52.9% median) | `0.584x [0.565, 0.601]` | **PASS** |
| `router` vs `always-cheap` | 5 | `+0.343 [+0.286, +0.390]` (+34.3pp) | `3.051x [2.957, 3.146]` (+9.3% median) | `1.646x [1.581, 1.704]` (+9.9% median) | `47.940x [46.207, 49.689]` | **PASS** |

### Success-Criterion Scorecard (Offline Replay)

| Criterion | Threshold | Observed (Offline Replay) | Status |
| --- | --- | --- | --- |
| Median token reduction vs `always-frontier` | `>= 30%` | **-70.9%** (7,153 vs 24,623) | Pass (replay) |
| Median token reduction vs `uniform-best-of-n` (`N=2`) | `>= 30%` | **-85.1%** (7,153 vs 48,073) | Pass (replay) |
| Paired solve rate vs `always-frontier` | `>= -2.0 pp` | **+3.8 pp** (93.33% vs 89.52%) | Pass (replay) |
| Median wall-clock overhead vs `always-frontier` | `<= +15%` | **-43.6%** (20.57s vs 36.48s; total `0.838x`) | Pass (replay) |
| `Manvi/bench/compare.py --fail-on-noise-floor` | Exit 0, zero conflicts | Exit 0, all 4 comparisons `PASS` | Pass (replay) |

---

## 5. Decision: **ITERATE**

We record an explicit **ITERATE** decision:

1. **Why not DROP**: The prototype meets every structural, safety, and statistical requirement in offline replay: zero production impact when the `research-task-router` feature or `WAYLODE_RESEARCH_TASK_ROUTER=1` is off, fail-safe fallback on incomplete/missing DevMap state, a hard 1-step escalation ceiling, and >70% median token reduction with +3.8pp solve-rate lift vs `always-frontier`, passing `Manvi/bench/compare.py --fail-on-noise-floor` with zero cell-assembly conflicts.
2. **Why not ADOPT yet**: This study was executed in a hermetic sandbox using offline replay rather than live provider APIs. Under the refutation criteria, no routing policy may be promoted into production `AgentDefaults`, `CampaignNode`, or `BestOfNCoordinator` until live paired `manvibench` runs (plugging a live `TaskExecutor` into `research_task_router::harness::run_paired_evaluation`) confirm that real cheap-tier first-pass accuracy, `ci_local` verification latency, and DevMap blast recall reproduce the replay gains above the live noise floor.
3. **Next iteration steps**:
   - Wire a live `TaskExecutor` adapter against real cheap/frontier provider endpoints and real `ci_local::run_ci_local_for` in an opt-in research runner.
   - Re-run all 21 `manvibench` tasks (`n >= 5` repeats) with live API telemetry and re-validate with `Manvi/bench/compare.py --fail-on-noise-floor`.
   - Re-evaluate thresholds (`max_cheap_files`, `selective_fanout_files`, `selective_fanout_modules`) and publish the final **ADOPT** or **DROP** verdict.
