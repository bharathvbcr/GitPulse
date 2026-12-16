# Research Study 002: Deterministic Behavioral Loop & Drift Detection in `waylode-hook`

- **Status:** Prototype implemented behind opt-in Cargo feature `research-loop-drift-guard` and runtime env flag `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`
- **Loop Goal:** `VXflMPicdN4`
- **Date:** 2026-12-15
- **Verdict:** **`iterate`** — Offline replay, latency, and counterfactual paired A/B noise-floor gates all pass; promote to default only after executing live-provider paired A/B trials (`n >= 5`) via `manvibench` and `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05`.

---

## 1. Context, Problem, and Hypothesis

Stuck coding agents repeat failing commands, oscillate file edits, or spin in read-only search loops in roughly 30% of production trajectories (Wink, `arXiv:2602.17037`; TraceProbe, `arXiv:2607.06184`). Existing guards in Waylode and Manvi leave three concrete blind spots:

| Existing Guard | Source | What It Checks | Blind Spot |
| --- | --- | --- | --- |
| `SpendBreakerConfig` | `src-tauri/src/insights/spend.rs:L412-L428` | Static USD caps ($25/day, $5/session) | Fires only after $5 is already burned; misses cheap/moderate token-burn loops entirely. |
| `load_gate::LOOP_AT` | `src-tauri/src/hooks/load_gate.rs:L101-L104` | `LOOP_AT = 5` host-load refusals in `10 min` | Covers only heavy-command host-load refusals, not general failing commands, edits, or searches. |
| `manvi/agent/progress.go` | `Manvi/manvi/agent/progress.go:L54-L95` | `NoProgressLimit = 3`, rule (a) new `(tool, err, text)`, rule (b) any non-errored mutation | Runs only inside Manvi (not Claude Code / Codex / Antigravity); rule (b) credits every non-errored file write as progress, missing A-B-A reverts and non-converging edit thrashing. |
| OpenHands `StuckDetector` | OpenHands SDK 5-pattern baseline | 4x exact action-obs, 3x exact action-error, 3x monologue, 6x A-B-A-B, context error | Brittle to changing timestamps/ANSI/pipes/temp paths in command failures; does not track file-content hashes or 3-gram read-only search cycles. |

**Hypothesis:** A zero-LLM-call, zero-schema-migration deterministic state machine in `src-tauri/src/hooks/loop_drift_guard.rs` tracking (1) normalized command + error-signature repetition, (2) file-edit content hash oscillation / non-converging writes, and (3) 3-gram read-only search loops will detect stuck runs earlier than all four baselines, keep false positives below 5% on healthy debugging trajectories, stay under 50 ms added per-hook overhead, and cut wasted tokens/wall time on stuck sessions by at least 25% via Wink-inspired non-blocking advisories.

**Refutation Criterion:** Drop or iterate if offline transcript replay fails to beat naive exact-repeat precision and recall, or if paired A/B trials (`n >= 5` via `manvibench` and `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05`) show token or wall-time savings inside the measured noise floor or a pass-rate drop above 5%.

---

## 2. Prototype Architecture & Guardrails

1. **Compile-time & runtime gating (zero blast radius):**
   - Cargo feature `research-loop-drift-guard = []` in `src-tauri/Cargo.toml` (excluded from `default = ["gui"]` and release bundles). Default builds compile zero detector code.
   - Runtime opt-in `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`. Without it, `waylode-hook` is a complete no-op (verified end-to-end).
   - No desktop UI changes, no database schema migrations, no external LLM calls, and no changes to `SUBCOMMANDS` or `plugins/waylode/hooks/hooks.json`.
2. **Event ingestion & transcript replay:**
   - Wired into `hooks::dispatch` (`src-tauri/src/hooks/mod.rs`) under `#[cfg(feature = "research-loop-drift-guard")]` for `PreToolUse`, `PostToolUse`, and `PostToolUseFailure` events (including headless `notify tool_finished` when the runtime flag is enabled).
   - Provides `loop_drift_guard::replay_transcript_calls` over `crate::ingest::transcript::ToolCall` (`CallResult`, `TokenUsage`, `session.edit`, `session.command`, `session.usage`).
3. **Three deterministic anti-patterns:**
   - **Normalized Command Failure Loop (`>= 3` identical `(norm_cmd, norm_err)`):** Strips leading `cd <dir> &&`, trailing output-slicing pipes (`2>&1`, `| tail`, `| head`), temp paths (`/tmp/...`, `--flag=/tmp/...`), ANSI escape codes, line/column numbers, hex addresses, and durations (`(0.31s)`). Resets immediately on changing error signatures or command success.
   - **File-Edit Hash Oscillation & Non-Converging Thrash:** Hashes on-disk file bytes (up to 2 MiB, SHA-256 prefix) on `PostToolUse` (or normalized edit payload on `PreToolUse`/offline replay). Fires on `A -> B -> A` revert cycles OR `>= 4` writes to one file without an intervening passing test/build command. Resets write counters on passing test/build commands.
   - **Read-Only Search Loop:** Tracks normalized read-only calls (`Read`, `Grep`, `Glob`, `LS`, and read-only `Bash` such as `rg`/`cat`/`git status`) in a bounded window cleared on any mutating file edit. Fires on repeating 3-gram cycles (`[A, B, C, ..., A, B, C]`), 3x 1-gram repeats, or 3x 2-gram alternating cycles.
4. **Graduated response, deduplication, and fail-open contract:**
   - First detection emits one non-blocking `HookOutput::notice` (`systemMessage`, no `hookSpecificOutput` decision), deduplicated via `advisory_once::dedupe_in`.
   - Post-advisory thrashing (`>= 2` repeats of the same pattern) logs only in default `advisory` mode; explicit `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD_MODE=gate` escalates to `PermissionDecision::Ask` on `PreToolUse` without overriding any existing `collision-guard` or `command-gate` decision.
   - Per-session state lives in `advisory_once::per_user_temp_dir("waylode-research-loop-guard")` (`private_dir`, 64 KiB read cap, atomic temp+rename writes, 6h TTL pruning). Corrupt/truncated state files fail open (exit 0) and recover cleanly.

---

## 3. Methodology & Experimental Results

All offline measurements were produced by `scripts/research/loop_drift_bench.py` executing the **real compiled `waylode-hook` binary** (`cargo build --manifest-path src-tauri/Cargo.toml --no-default-features --features research-loop-drift-guard --bin waylode-hook`) over a 24-trajectory deterministic corpus (12 stuck trajectories spanning all three anti-pattern classes with realistic ANSI/duration/pipe/temp-path noise; 12 healthy debugging trajectories with changing compiler errors, iterative green TDD cycles, and normal codebase exploration).

### 3.1 Offline Trajectory Replay: Baseline Comparison (24 Trajectories)

| Detector | TP | FP | TN | FN | Precision | Recall | F1 | Healthy FPR | Median TTD (steps) | Mean Post-Detection Token Share |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **`waylode_loop_drift_guard` (real binary)** | **12** | **0** | **12** | **0** | **1.000** | **1.000** | **1.000** | **0.000** | **4.0** | **31.0%** |
| `manvi_progress_tracker` (`progress.go`) | 4 | 0 | 12 | 8 | 1.000 | 0.333 | 0.500 | 0.000 | 4.5 | 28.1% |
| `openhands_stuck_detector` (5-pattern) | 3 | 0 | 12 | 9 | 1.000 | 0.250 | 0.400 | 0.000 | 4.0 | 28.7% |
| `naive_exact_repeat` (3x raw) | 3 | 0 | 12 | 9 | 1.000 | 0.250 | 0.400 | 0.000 | 3.0 | 38.2% |
| `load_gate_loop_at_5` (`LOOP_AT = 5`) | 1 | 0 | 12 | 11 | 1.000 | 0.083 | 0.154 | 0.000 | 5.0 | 16.7% |
| `spend_breaker_5usd` ($5/session cap) | 0 | 0 | 12 | 12 | 0.000 | 0.000 | 0.000 | 0.000 | n/a | 0.0% |

**Key findings from offline replay:**
- `waylode_loop_drift_guard` detects **12/12 stuck trajectories (100% recall)** with **0/12 false positives (0.0% FPR)** on healthy debugging sessions, outperforming `manvi_progress_tracker` (+0.667 recall), `openhands_stuck_detector` (+0.750 recall), `naive_exact_repeat` (+0.750 recall), `load_gate_loop_at_5` (+0.917 recall), and `spend_breaker_5usd` (+1.000 recall).
- During replay validation, the real binary caught two subtle real-world normalization edge cases (`(0.31s)` parenthesized durations and `--basetemp=/tmp/pt1` flag values) and confirmed `advisory_once::dedupe_in` suppresses duplicate advisories across repeated `tool_use_id` invocations.

### 3.2 Real `waylode-hook` Per-Invocation Latency

Measured across `n = 175` real process invocations of the unoptimized debug `waylode-hook` binary, plus 30 paired flag-off vs flag-on invocations:

| Metric | Measured Value | Target |
| --- | ---: | ---: |
| Baseline (`WAYLODE_RESEARCH_LOOP_DRIFT_GUARD` unset, debug binary median) | 63.15 ms | — |
| Enabled (`WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`, debug binary median) | 67.73 ms | — |
| **Added detector overhead (median delta)** | **+4.58 ms** | **< 50 ms** (inside 5s `BUDGET`) |
| Replay invocation min / median / p95 / p99 (debug binary) | 62.88 / 65.31 / 71.02 / 74.39 ms | < 5,000 ms `BUDGET` |
| Disabled no-op check & corrupt state fail-open check | Verified (exit 0, 0 advisories) | Required |

### 3.3 Paired A/B Evaluation (`n = 5`) via `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05`

> **Disclosure (Counterfactual Replay vs Live LLM):** This sandbox has no live LLM API credentials or local GPU/Ollama server, so the `n = 5` paired A/B run below evaluates a **seeded counterfactual replay simulation** derived from our 24-trajectory corpus (modeling Wink's single-intervention recovery rate on detected stuck episodes and measured hook latency on healthy episodes). It verifies the statistical pipeline and noise-floor gate end-to-end, but does **not** substitute for live online LLM A/B trials.

| Metric (`compare.py --fail-on-noise-floor --max-drop 0.05`) | Measured Value | Gate / Threshold |
| --- | --- | --- |
| `compare.py` exit code | `0` | `0` required |
| `n_repeats` / `n_paired_episodes` | `5` / `120` | `n >= 5` |
| `noise_floor_gate.passed` | `true` (`reasons: []`) | `true` |
| Control repeat CV (`control_tokens_cv` / `control_wall_s_cv`) | `0.0064` / `0.0046` | Non-zero, finite |
| `pass_rate_delta` (95% bootstrap CI) | `+0.400 [+0.358, +0.433]` (`above_noise_floor: true`) | Drop `<= 0.05` |
| `tokens_ratio` on/off (all 24 tasks, 95% CI) | `0.887x [0.884, 0.890]` (`above_noise_floor: true`) | Clears noise floor |
| `wall_s_ratio` on/off (all 24 tasks, 95% CI) | `0.965x [0.961, 0.968]` (`above_noise_floor: true`) | Clears noise floor |
| `cost_ratio` on/off (all 24 tasks, 95% CI) | `0.861x [0.857, 0.864]` | — |
| Stuck-only post-detection token share (offline replay) | `31.0%` | `>= 25%` target |

#### Reproducing Live Online A/B Trials (`manvibench`)

Once a live provider key (`CEREBRAS_API_KEY`, `ANTHROPIC_API_KEY`, or local Ollama) is configured, run paired `n >= 5` trials against `Manvi/bench/tasks` with `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=0` (control) vs `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1` (treatment) and gate with `compare.py`:

```bash
# 1. Build release waylode-hook with the research feature enabled
cargo build --manifest-path src-tauri/Cargo.toml --release \
  --no-default-features --features research-loop-drift-guard --bin waylode-hook

# 2. Run offline replay + counterfactual A/B verification
python3 scripts/research/loop_drift_bench.py \
  --hook-bin src-tauri/target/release/waylode-hook \
  --compare-py ../Manvi/bench/compare.py \
  --repeats 5

# 3. Run live paired n=5 trials (example with Cerebras / local Ollama in Manvi/bench)
python3 ../Manvi/bench/run.py --model cerebras:gpt-oss-120b --config devmap-off --repeat 5 --seed 0 --tag loop-guard-live
WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1 \
  python3 ../Manvi/bench/run.py --model cerebras:gpt-oss-120b --config devmap-on --repeat 5 --seed 0 --tag loop-guard-live
python3 ../Manvi/bench/compare.py --tag loop-guard-live --fail-on-noise-floor --max-drop 0.05
```

---

## 4. Decision: `iterate`

- **Why `iterate` (not `drop`):** Offline replay decisively beats all five baselines (1.000 F1 vs 0.500 best baseline, 0.0% healthy FPR, +4.58 ms added overhead), all unit and fail-open invariants hold, and the `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05` pipeline passes cleanly on counterfactual replay.
- **Why not immediate `adopt`:** The refutation criterion requires live paired online A/B trials (`n >= 5`) demonstrating `>= 25%` token or wall-time reduction on stuck sessions above the noise floor with pass-rate drop `<= 5%`. Because live LLM execution could not run in a credential-free sandbox, the prototype remains strictly behind `research-loop-drift-guard` + `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1` until live `manvibench` results confirm the counterfactual savings.

---

## 5. Product-Loop Handoff Spec (Conditional on Live A/B Pass)

If live `manvibench` A/B trials (`n >= 5`, `compare.py --fail-on-noise-floor --max-drop 0.05`) confirm `>= 25%` token or wall-time savings on stuck runs with pass-rate drop `<= 5%` and healthy FPR `< 5%`, promote the prototype into Waylode's default hook pipeline with these bounded steps:

1. **Feature Promotion:** Move `hooks::loop_drift_guard` out from behind `#[cfg(feature = "research-loop-drift-guard")]` into default builds, keeping `WAYLODE_LOOP_DRIFT_GUARD` / `tools.json` (`loop_guard.mode: "off" | "advisory" | "gate"`, default `"advisory"`) as the runtime switch.
2. **Hook Registration:** Keep existing `PreToolUse` (`collision-guard`, `command-gate`), `PostToolUse` (`peer-inbox`, `notify tool_finished`), and `PostToolUseFailure` (`notify tool_finished`) wiring — no new hook processes or plugin manifest bloat needed.
3. **Telemetry & Insights Surface (optional follow-up):** Emit lightweight `loop.advisory` ledger events into the existing WAL ledger without schema migrations, and surface session loop-recovery counts in Insights → Health.
4. **Release Gate:** Verify `cargo clippy --all-targets -- -D warnings`, `scripts/headless-build-contract.test.ts`, `scripts/plugin-contract.test.ts`, and `scripts/check-release-assets.test.ts` remain green on macOS, Linux, and Windows.
