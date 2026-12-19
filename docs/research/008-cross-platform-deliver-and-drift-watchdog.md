# Study 008: Cross-Platform AgentDeliver and Deterministic Drift Watchdog

- **Status:** Complete
- **Decision:** **`iterate`** (ship cross-platform Unix `Request::AgentDeliver` live wakeups immediately; keep the deterministic stuck-agent & scope-drift watchdog double-gated behind `research-drift-watchdog` + `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1` pending live multi-agent campaign soak testing before default-build promotion; defer proactive collision push to Study 009)
- **Feature Gate:** Cargo feature `research-drift-watchdog` (disabled in `default = ["gui"]` and `--no-default-features`) + runtime environment guard `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1`
- **Prototype Surface:** `src-tauri/src/engine/research_drift_watchdog/`, `src-tauri/src/engine/agent_bus.rs` (`agent_bus::watchdog`), `src-tauri/src/campaigns/dag.rs` (`CampaignDagSupervisor::sweep_watchdog`), `src-tauri/examples/waylode-drift-watchdog.rs`, `src-tauri/tests/research_drift_watchdog.rs`, `src-tauri/tests/unix_agent_deliver.rs`

## 1. Problem Statement

1. **macOS-only live wakeups:** Desktop A2A wake delivery through `desktop::instance::Request::AgentDeliver` was gated behind `#[cfg(target_os = "macos")]` (`src-tauri/src/mcp/a2a.rs`, `src-tauri/src/desktop/mod.rs`, `src-tauri/src/desktop_headless.rs`), even though `src-tauri/src/local_socket.rs` already implements `0700`/`0600` private Unix sockets with peer UID verification across Linux, BSD, and macOS (`SO_PEERCRED` / `getpeereid`). On Linux workstations, `reach_desktop_agent_deliver` unconditionally returned `None`, leaving hosted agents without live wakeups.
2. **Multi-hour silent stalls and undetected drift:** Neither `agent_bus` (`LANE_CLAIM_TTL_MS = 4 hours` at `src-tauri/src/engine/agent_bus.rs:L60`) nor `CampaignDagSupervisor` (`src-tauri/src/campaigns/dag.rs`) detected stale heartbeats, failing retry loops, oscillating file edits, or edits outside a lane's declared `sparse_cone` / `lease_scopes`.
3. **Conflated collision-push tradeoffs:** Proactive background collision push (`scan_parallel_agent_radar`) introduces interruption and token-cost tradeoffs that should not be coupled with deterministic stall/drift detection.

## 2. Literature Grounding

- **CoAgent (`arXiv:2606.15376v1`, Lyu et al.)** demonstrates that advisory push notifications on shared-state writes achieve a **1.4× speedup** within **5% of serial correctness** at **1.15× token cost** across 10 contended multi-agent workloads, compared to a **13%** pass rate for uncoordinated execution.
- Because proactive collision push incurs measurable token overhead (`~1.15×`) and interrupts active agent turns, Study 008 isolates **zero-token, deterministic** stall and scope-drift detection (plus cross-platform Unix `AgentDeliver` transport) first, and establishes a clean handoff boundary for evaluating CoAgent-style proactive collision push in **Study 009**.

## 3. Falsifiable Hypothesis and Refutation Criteria

### Hypothesis

Lifting `desktop::instance` and `Request::AgentDeliver` from `#[cfg(target_os = "macos")]` to `#[cfg(unix)]` unlocks reliable live wakeups on Linux with clean mailbox fallback, and adding a double-gated deterministic watchdog (`research-drift-watchdog` + `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1`) cuts stall detection latency from **4 hours** (`14,400 s`) to **<= 60 seconds** with **0 extra LLM tokens**, **<= 5% false positives**, and **< 50 ms** sweep latency at **100 concurrent branches**.

### Refutation Thresholds (Stated Before Coding)

| Criterion | Pass Threshold | Refutation Condition (`drop` / redesign) |
| --- | --- | --- |
| False-positive rate on normal multi-step edits | `<= 5.0%` | `> 5.0%` false-positive stall or drift flags |
| Watchdog sweep latency at 100 concurrent branches | `< 50.0 ms` | `>= 50.0 ms` at 100 concurrent branches |
| Fault detection latency (stale heartbeat, retry loop, oscillation, scope drift) | `<= 60 s` | `> 60 s` or missed injected faults |
| Linux `AgentDeliver` reliability | Live Unix wake + mailbox fallback + repo trust + `0700`/`0600` socket green | Any failure in live wake, fallback, or security checks |
| Build & repository safety | Zero `Cargo.lock` diff, zero working-tree/ref mutations, `headless-build-contract.test.ts` green, pull-only radar unchanged | Any added crate, Git mutation, or headless contract regression |

## 4. Architecture and Guardrails

- **Cross-Platform `AgentDeliver` (`#[cfg(unix)]`):**
  - Lifted `desktop::instance` (`src-tauri/src/desktop/mod.rs`, `src-tauri/src/desktop_headless.rs`), `reach_desktop_agent_deliver` (`src-tauri/src/mcp/a2a.rs`), and `serve_agent_deliver` (`src-tauri/src/desktop/mod.rs`) to `#[cfg(unix)]`, backed by `local_socket::bind_private` (`0700` dir, `0600` socket, `SO_PEERCRED`/`getpeereid` peer UID checks) and `repository_trust::require` verification.
  - Non-Unix targets retain the `None` return path in `reach_desktop_agent_deliver` and fall back cleanly to the durable mailbox.
  - Non-macOS Unix GUI builds bind `desktop::instance::claim` during setup in `src-tauri/src/lib.rs`, attach `desktop::serve_agent_deliver`, and shut down cleanly on `RunEvent::Exit`.
- **Double-Gated Deterministic Watchdog (`research-drift-watchdog`):**
  - Compiled only with `--features research-drift-watchdog` (disabled in `default = ["gui"]` and `--no-default-features`; zero prototype symbols linked in either default build; zero crates added to `Cargo.lock`).
  - Refuses execution at runtime unless `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1` (`require_runtime_flag`).
  - Four deterministic, zero-LLM-cost detectors in `src-tauri/src/engine/research_drift_watchdog/`:
    1. `StaleHeartbeat`: `now_ms - last_heartbeat_ms >= 60_000` (vs 4-hour `LANE_CLAIM_TTL_MS`).
    2. `RetryLoop`: `consecutive_retries >= 3`.
    3. `EditOscillation`: bounded rolling file-hash window (`size = 8`) collapsing consecutive duplicate writes and flagging `>= 2` non-adjacent hash revisits (`A -> B -> A -> B`), avoiding false positives on linear multi-step edits or a single intentional revert.
    4. `ScopeDrift`: normalized repo-relative path check (rejecting `..` traversal and absolute paths) against `sparse_cone` and `lease_scopes`.
  - **Local-First & Read-Only Exposure:**
    - `agent_bus::watchdog` persists bounded telemetry exclusively under `<git-common-dir>/gitpulse/lanes/watchdog.json` (`0600` atomic write under `.bus.lock`) and exposes strictly read-only `read_watchdog_bus_status` with zero working-tree or Git-ref mutations.
    - `CampaignDagSupervisor::sweep_watchdog` evaluates running DAG nodes and appends structured `"watchdog_alert"` entries to the hash-chained campaign bulletin, paired with `CampaignDagSupervisor::cancel_node` for coordinator intervention.
    - Pull-only `waylode_worktree_radar` (`src-tauri/src/mcp/mod.rs:L7194-L7213`) and the `radar` resource (`src-tauri/src/mcp/resources.rs:L771-L775`) remain completely unchanged.

## 5. Reproducible Benchmark Results & Verification

### Methodology

Executed on Linux (`x86_64-unknown-linux-gnu`) via the standalone benchmark harness (`N = 9` interleaved rounds comparing baseline 4-hour TTL-only scan against the full 4-detector deterministic watchdog across 10, 50, and 100 concurrent branches, plus a 100-branch normal multi-step edit false-positive audit):

```bash
WAYLODE_RESEARCH_DRIFT_WATCHDOG=1 cargo run --no-default-features \
  --features research-drift-watchdog --locked --example waylode-drift-watchdog
```

### Timing Noise Floor (`n = 9` samples)

- Median: **`0.000030 ms`** (`30 ns`)
- IQR (`Q3 - Q1`): **`0.000004 ms`** (`4 ns`)
- Min / Max: `0.000028 ms` / `0.000266 ms`

### Interleaved Min-of-N Sweep Benchmarks (`N = 9` rounds, unoptimized dev build)

| Concurrent Branches | Baseline TTL-Only Min (ms) | Baseline Median (ms) | Baseline Detected (at 60s) | Watchdog Min (ms) | Watchdog Median (ms) | Watchdog IQR (ms) | Watchdog Flagged | Budget (`< 50 ms`) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10 | 0.0005 | 0.0005 | 0/10 | **0.0938** | 0.0965 | 0.0106 | 4/10 (100% of injected) | **PASS** |
| 50 | 0.0008 | 0.0009 | 0/50 | **0.4541** | 0.5023 | 0.0561 | 20/50 (100% of injected) | **PASS** |
| 100 | 0.0015 | 0.0017 | 0/100 | **0.9514** | 0.9614 | 0.0649 | 40/100 (100% of injected) | **PASS** |

### Evaluation Against Refutation Criteria

1. **False-positive rate (`<= 5.0%`):** **PASS** — `0/100` (`0.00%`) flagged across 100 normal multi-step edit branches (including 10 branches with a single intentional revert `H1 -> H2 -> H3 -> H2`).
2. **Sweep latency at 100 concurrent branches (`< 50.0 ms`):** **PASS** — **`0.9514 ms`** min / **`0.9614 ms`** median (~52× faster than the 50 ms budget even in an unoptimized debug build, with tight IQR `0.0649 ms` and zero LLM calls).
3. **Fault detection latency (`<= 60 s`):** **PASS** — injected 60s stale heartbeats, 3-retry loops, `A -> B -> A -> B` file-hash oscillations, and out-of-cone/out-of-lease edits are all flagged deterministically at `<= 60 s` (down from 4 hours = `14,400 s`, a **240× reduction** in stall detection latency).
4. **Linux `AgentDeliver` reliability:** **PASS** — `cargo test --locked --test unix_agent_deliver` passed 10/10 on Linux, proving out-of-process `waylode-mcp` delivers live `Request::AgentDeliver` wakeups over a `0700`/`0600` Unix socket, falls back cleanly to the durable mailbox when no desktop owner is running, and rejects untrusted repositories in `serve_agent_deliver`.
5. **Build & repository safety:** **PASS** — `scripts/headless-build-contract.test.ts` passed 20/20; `cargo test --no-default-features --features research-drift-watchdog --locked --test research_drift_watchdog` passed 12/12; both default `gui` and `--no-default-features` builds compile with zero warnings and zero `research_drift_watchdog` symbols linked; `git diff src-tauri/Cargo.lock` is empty; working tree and Git refs remain untouched.

## 6. Decision: `iterate`

- **Ship now (cross-platform `AgentDeliver`):** Lifting `desktop::instance`, `reach_desktop_agent_deliver`, and `serve_agent_deliver` to `#[cfg(unix)]` has zero new dependencies, preserves all existing trust/permission/UID defenses, and passes cross-process Linux integration tests.
- **Iterate before default-build promotion (deterministic watchdog):** Every falsifiable Study 008 threshold passed with wide margin (`0.00%` false positives, `0.95 ms` at 100 branches, `100%` recall on all 4 fault classes). Before promoting `research-drift-watchdog` out of its double-gate into the default build, run an opt-in soak over >= 20 real multi-agent campaigns to verify empirical false-positive rates under noisy builds/linters and tune `stale_heartbeat_ms` for long-running compile steps.

## 7. Handoff & Design Boundary for Study 009: CoAgent-Style Proactive Collision Push

Study 008 intentionally leaves pull-only `waylode_worktree_radar` (`src-tauri/src/mcp/mod.rs:L7194-L7213`) and the `radar` MCP resource (`src-tauri/src/mcp/resources.rs:L771-L775`) untouched. Study 009 should evaluate CoAgent-style (`arXiv:2606.15376v1`) advisory push notifications over the now cross-platform Unix `AgentDeliver` channel under a separate double-gate (`research-collision-push` + `WAYLODE_RESEARCH_COLLISION_PUSH=1`):

1. **Scope boundary:** Study 009 subscribes to shared-state write events (claim overlaps, 1-hop CSR semantic hazards, and quarantined `merge-tree` conflicts from `scan_parallel_agent_radar`) and delivers bounded, deduplicated advisory notifications to affected peer lanes via `Request::AgentDeliver` / mailbox.
2. **Required Study 009 metrics & refutation thresholds:**
   - Measure **wall-clock speedup** and **merge/pass rate** vs pull-only radar across contended multi-agent workloads (target: approach CoAgent's `>= 1.25×` speedup and `<= 5%` drop from serial correctness).
   - Measure **token overhead** and **unnecessary turn-interruption rate** (refute/drop if token overhead exceeds `1.20×` or spurious collision interruptions exceed `10%` of turns).
   - Enforce strict per-lane cooldown and hop limits so advisory pushes can never form notification storms.
