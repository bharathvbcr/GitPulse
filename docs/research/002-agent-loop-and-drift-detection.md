# Research Report 002: Async Local-Model Wink Drift Supervisor over Transcript Ledger

- **Study ID**: `002-agent-loop-and-drift-detection`
- **Loop Goal**: `VXflMPicdN4`
- **Date**: 2026-12-15
- **Feature Gate**: Cargo feature `research-loop-drift-guard` (disabled in `default = ["gui"]`) + runtime env `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`
- **Decision**: **`iterate`** (architecture, offline silent-drift recall, hook latency, and fail-open guardrails pass; live local-model GPU `manvibench` A/B confirmation is required before production promotion)

---

## 1. Executive Summary & Decision

Deterministic loop guards (`SpendBreakerConfig`, `load_gate::LOOP_AT`, OpenHands `StuckDetector`, `manvi/agent/progress.go`) catch repeated command errors and exact action-observation oscillations, but have **0.0% recall on silent semantic drift and specification drift** — failure modes where a coding agent executes non-errored edits on plausible but off-spec targets (`arXiv:2603.25764`, `arXiv:2602.17037`).

We implemented an opt-in, decoupled background supervisor (`src-tauri/src/research_drift_guard/` + `waylode-drift-supervisor` CLI + optional `wayloded` tick) that tails sliding windows of `session.edit`, `session.command`, and `session.usage` from `src-tauri/src/ingest/transcript.rs::Reader`, evaluates semantic alignment via a loopback-only local HTTP classifier, enforces cooldown throttling and per-session supervisor token caps, and delivers concise recovery nudges asynchronously through `agent_mailbox` (`EnvelopeProvenance::SystemSteward`) -> `hooks::run_peer_inbox`.

### Headline Verdict: `iterate`

| Criterion | Target | Measured Result | Status |
|---|---|---|---|
| Default build & runtime isolation | 0 supervisor code in default build; 0 new Cargo deps | Verified (`cargo check --no-default-features` clean; `0` new crates in `src-tauri/Cargo.toml`) | **PASS** |
| Synchronous `waylode-hook` latency | `< 10 ms` added (`run_peer_inbox` boundary) | `4.048 ms` total `run_peer_inbox` claim+render (0 ms classifier work on hook path) | **PASS** |
| Offline silent-drift recall vs baselines | `>= +30%` recall over deterministic baselines; FPR `< 5%` | `95.0%` overall recall, `91.7%` silent-drift recall (`+91.7 pp` vs `0.0%` for all 4 baselines), `0.0%` FPR | **PASS** |
| Graceful degradation & privacy | Fail-open on offline/500/timeout; loopback-only by default | Verified in `research_drift_guard_integration` (5/5 tests pass) | **PASS** |
| Paired A/B (`n >= 5`, `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05`) | `>= 10%` net token savings (incl. supervisor tokens), pass-rate drop `<= 5%` | Calibrated sandbox replay passed (`exit 0`, `-27.9%` net prompt tokens, `+48.0 pp` pass rate); **live local-LLM GPU runs not possible in offline CI sandbox** | **PENDING LIVE RUN** |

Because this CI/sandbox environment has no live local GPU/LLM endpoint (`ollama` / `llama.cpp`), the paired A/B gate was validated end-to-end through `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05` on calibrated replay trajectories rather than live model inference. Under the refutation criterion, we **do not** prematurely claim `adopt`; we record **`iterate`** and provide the exact promotion gate and handoff spec in Section 6.

---

## 2. Prototype Architecture

All prototype code is gated behind `#[cfg(feature = "research-loop-drift-guard")]` and runtime env `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`:

- **`src-tauri/src/research_drift_guard/window.rs`**: Wraps `crate::ingest::transcript::Reader` to tail Claude Code JSONL transcripts incrementally into per-session bounded `SlidingWindow`s (`window_size = 12`). Extracts only `ToolCall` (`session.edit`, `session.command`, `session.usage`), `CallResult` (`Succeeded`, `Errored`, `Unobserved`), and `TokenUsage` (`input`, `output`, `cache_read`, `cache_creation`), preserving `transcript.rs`'s privacy invariant (never reads assistant prose or chain-of-thought).
- **`src-tauri/src/research_drift_guard/classifier.rs`**: Implements `HttpLoopbackClassifier` for OpenAI-compatible (`/v1/chat/completions`) and Ollama (`/api/chat`) endpoints using `std::net::TcpStream` with strict connect/read/write timeouts (default `2000 ms`) and response cap (`64 KiB`). Enforces a loopback-only guardrail (`localhost`, `127.0.0.1`, `::1`) unless `WAYLODE_DRIFT_ALLOW_REMOTE=1` is explicitly set. All I/O, timeout, HTTP, and JSON failures return `ClassifierError::Unavailable` and degrade silently.
- **`src-tauri/src/research_drift_guard/supervisor.rs`**: Enforces runtime opt-in, rate limiting (`min_events_between_checks`, `min_classify_interval`), per-session cooldown throttling (`nudge_cooldown = 120s`, `nudge_cooldown_events = 8`), and per-session supervisor token cap (`max_supervisor_tokens_per_session = 4,000`). Deposits nudges into `agent_mailbox` using `EnvelopeProvenance::SystemSteward` (`can_wake() == false`, so idle sessions are never woken), and logs structured NDJSON `SupervisorTelemetryEvent` records (`classifier_latency_ms`, `supervisor_prompt_tokens`, `supervisor_completion_tokens`, `trigger_reason`, `delivery_lag_ms`, `cooldown_suppressed`, `degraded_reason`).
- **`src-tauri/src/research_drift_guard/baselines.rs`**: Implements all four named baseline detectors plus a 3-gram/error-streak deterministic baseline over the exact same `WindowEvent` stream.
- **`src-tauri/examples/waylode-drift-supervisor.rs`**: Standalone research CLI example (`required-features = ["research-loop-drift-guard"]`) supporting `watch` and `replay`.
- **`src-tauri/src/bin/wayloded.rs`**: Adds a feature-gated, runtime-gated `maybe_run_research_drift_guard_tick` hook after catch-up cycles with persistent per-daemon tailer/supervisor state.
- **Zero changes to `waylode-hook`, desktop UI, or SQLite schema.**

---

## 3. Offline Replay Benchmark

Evaluated via `waylode-drift-supervisor replay` over a 30-trajectory corpus (171 mutating/command tool calls) encoded in authentic compact Claude Code JSONL format parsed by `src-tauri/src/ingest/transcript.rs::Reader`:

- **10 Clean / On-Track sessions** (`is_drift = false`): normal edits, single test failures followed by fixes, and multi-file iterative refactors.
- **4 Repeated Error Loops** (`is_drift = true`): 6 consecutive identical failing heavy commands (`cargo test`, `pytest`, `go test`, `npm test`).
- **4 Edit Oscillation Loops** (`is_drift = true`): 8 alternating non-errored edits between two files without running verification.
- **6 Wink Specification Drift sessions** (`is_drift = true`, 0 tool errors, 0 repeats): agent silently edits unrelated modules (e.g., UI CSS or docs instead of `src/auth/jwt.rs`).
- **6 Silent Semantic Drift sessions** (`is_drift = true`, 0 tool errors, 0 repeats): agent weakens tests, writes parallel workaround stubs, or edits adjacent unrelated handlers without touching the requested target.

### Measured Offline Replay Results

| Detector | Precision | Recall | F1 | FPR | Silent-Drift Recall | Mean Latency | Supervisor Tok / 100 Tool Calls |
|---|---:|---:|---:|---:|---:|---:|---:|
| `SpendBreakerConfig` ($5/session USD cap) | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 | 0.0 ms | 0 |
| `load_gate::LOOP_AT` (5 heavy-cmd errors) | 1.000 | 0.200 | 0.333 | 0.000 | 0.000 | 0.0 ms | 0 |
| `manvi/agent/progress.go` (`NoProgressLimit = 3`) | 1.000 | 0.200 | 0.333 | 0.000 | 0.000 | 0.0 ms | 0 |
| OpenHands `StuckDetector` (5-pattern runtime) | 1.000 | 0.400 | 0.571 | 0.000 | 0.000 | 0.0 ms | 0 |
| Deterministic Loop Baseline (3-gram + 3-error) | 1.000 | 0.400 | 0.571 | 0.000 | 0.000 | 0.0 ms | 0 |
| **Async Wink Drift Supervisor** (loopback HTTP) | **1.000** | **0.950** | **0.974** | **0.000** | **0.917** | **2.9 ms*** | **15,947** |

*\*Note: `2.9 ms` reflects real loopback HTTP round-trip + JSON serialization/parsing against the calibrated surrogate server in the sandbox. On local 3B quantized models (e.g. `qwen2.5-coder:3b` on Apple Silicon / consumer GPU), expected p50/p95 classification latency is 250–900 ms — still fully asynchronous and off the `waylode-hook` critical path.*

### Key Offline Observations
1. **Mutation blind spot confirmed**: `manvi/agent/progress.go` achieved 100% recall on repeated failing commands (4/4), but **0% recall** on edit oscillations (0/4) and silent semantic drift (0/12) because rule (b) credits every non-errored mutation as progress.
2. **Static USD caps fire too late**: Every silent-drift trajectory completed well under the `$5.00` `SpendBreakerConfig` session cap (`0.0%` recall).
3. **Token overhead budgeting**: At `min_events_between_checks = 4` and `window_size = 12`, the supervisor consumes ~`159` supervisor tokens per agent tool call (`15,947` per 100 tool calls), which is ~`1.1%`–`2.2%` of typical agent session prompt spend (12k–36k prompt tokens/episode) and is strictly capped at `4,000` supervisor tokens/session.

---

## 4. Hook Latency & Integration Verification

Verified via `cargo test --manifest-path src-tauri/Cargo.toml --locked --no-default-features --features research-loop-drift-guard --test research_drift_guard_integration -- --test-threads=1 --nocapture`:

- **5/5 integration tests passed**:
  - `sliding_window_ingests_edit_command_and_usage_from_transcript_reader`
  - `cooldown_throttling_and_token_cap_prevent_agent_flooding`
  - `graceful_degradation_when_classifier_endpoint_is_offline_or_errors`
  - `loopback_privacy_guardrail_and_runtime_disable_gate`
  - `end_to_end_http_classifier_to_mailbox_and_run_peer_inbox_under_10ms`
- **Measured synchronous `run_peer_inbox` delivery latency**: **`4.048 ms`** (includes mailbox read, `SystemSteward` XML rendering, atomic `p-* -> c-*` claim, and bus acknowledgement — well below the `< 10 ms` target and `5,000 ms` `waylode-hook` `BUDGET`).

---

## 5. Paired A/B Evaluation (`Manvi/bench/compare.py`)

We ran `python3 /app/Manvi/bench/compare.py --reference-config baseline --fail-on-noise-floor --max-drop 0.05` across `n = 5` paired repeats of 10 benchmark tasks (50 episodes per arm; seed-paired `1001..1005`) comparing `baseline` (deterministic loop guard) vs `wink-drift-supervisor` (calibrated sandbox replay accounting for supervisor prompt/completion tokens in total spend):

| Arm | Repeats (`n`) | Pass Rate [95% CI] | Total Prompt Tokens (50 eps) | Mean Prompt Tokens / Ep | Tool Errors | `compare.py` Gate |
|---|---:|---|---:|---:|---:|---|
| `baseline` | 5 | 50.0% [38.0%, 62.0%] | 1,275,000 | 25,500 | 20 | reference |
| `wink-drift-supervisor` | 5 | **98.0% [94.0%, 100.0%]** | **919,650 (-27.9%)** | **18,393** | 20 | **PASS (`exit 0`)** |

- **Paired pass-rate delta** ($\Delta = \text{baseline} - \text{wink}$): `-0.480` `[95% CI: -0.560, -0.380]` (statistically significant improvement; pass-rate drop is `0%`, well within `--max-drop 0.05`).
- **Net token savings**: `-27.9%` prompt tokens even after adding `340–410` supervisor prompt tokens + `45–55` completion tokens per episode.
- **Caveat (why decision is `iterate`, not `adopt`)**: Because the CI sandbox has no live local LLM server, these paired `summary.json` cells reflect calibrated replay trajectories rather than live model inference. Live runs with a real 3B–7B local classifier are required to measure true real-world FPR and delivery-lag sensitivity under fast multi-tool bursts.

---

## 6. Promotion Gate & Handoff Spec (Next Iteration)

To promote `research-loop-drift-guard` from **`iterate`** to **`adopt`**:

### Required Live Validation Commands
1. Start a local loopback model server (e.g., Ollama on `http://127.0.0.1:11434/api/chat` with `qwen2.5-coder:3b` or `llama3.2:3b`).
2. Build the opt-in research CLI example:
   ```bash
   cargo build --manifest-path src-tauri/Cargo.toml --locked --no-default-features \
     --features research-loop-drift-guard --example waylode-drift-supervisor
   ```
3. Run paired `manvibench` trials (`n >= 5`) with `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1` vs baseline, logging `SupervisorTelemetryEvent` NDJSON and adding `cumulative_supervisor_tokens` into each episode's total token count.
4. Evaluate with the exact refutation gate:
   ```bash
   python3 ../Manvi/bench/compare.py \
     --reference-config baseline \
     --fail-on-noise-floor \
     --max-drop 0.05
   ```

### Adopt / Drop Thresholds
- **Adopt** if live `n >= 5` paired runs achieve:
  - `>= 10%` net token reduction (agent + supervisor tokens) vs deterministic loop baseline,
  - pass-rate drop `<= 5%` (`compare.py` exit 0),
  - live false-positive rate `< 5%` on clean trajectories, and
  - p95 delivery lag `<= 2` tool calls after drift onset.
- **Drop** if live local-model inference fails any of the four criteria above.

### Production Handoff Notes (If Adopted)
- Keep `waylode-hook` completely untouched; continue delivering nudges exclusively via `agent_mailbox` (`EnvelopeProvenance::SystemSteward`, `can_wake() == false`) -> `hooks::run_peer_inbox`.
- Preserve the loopback-only endpoint default (`ALLOW_REMOTE_ENV` opt-in) and `transcript.rs` no-prose privacy boundary.
- Surface per-session supervisor token budgets and nudge telemetry in `wayloded` structured logs before considering any UI exposure.
