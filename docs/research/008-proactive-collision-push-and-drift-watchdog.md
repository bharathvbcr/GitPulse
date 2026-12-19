# Study 008: Proactive Collision Push Advisories and Deterministic Drift Watchdog

- **Status:** Complete
- **Decision:** **`iterate`** (adopt cross-platform Unix `AgentDeliver` immediately; iterate on the double-gated push collision coordinator and deterministic drift watchdog in opt-in multi-agent trials before enabling by default)
- **Feature Gate:** Cargo feature `research-push-watchdog` (disabled in `default = ["gui"]` and `--no-default-features`) + runtime environment guard `WAYLODE_RESEARCH_PUSH_WATCHDOG=1`
- **Prototype Surface:** `src-tauri/src/engine/research_push_watchdog/`, `src-tauri/src/engine/agent_bus.rs`, `src-tauri/src/campaigns/dag.rs`, `src-tauri/examples/waylode-push-watchdog.rs`, `src-tauri/tests/research_push_watchdog.rs`
- **Cross-Platform Transport Surface:** `src-tauri/src/desktop/mod.rs`, `src-tauri/src/desktop_headless.rs`, `src-tauri/src/mcp/a2a.rs`, `src-tauri/src/mcp/a2a_tests.rs`

## 1. Problem Statement

Parallel coding agents running across sibling Git worktrees in Waylode previously suffered from three structural coordination gaps:

1. **Pull-only collision detection:** `scan_parallel_agent_radar` (`src-tauri/src/engine/agent_bus.rs:L7196-L7283`) was invoked only on explicit pull requests via `waylode_worktree_radar` (`src-tauri/src/mcp/mod.rs:L7194-L7213`) and the `radar` resource (`src-tauri/src/mcp/resources.rs:L771-L775`). Agents editing overlapping files or 1-hop CSR caller/callee symbols received zero proactive warning before diverging.
2. **macOS-only live wake delivery:** `desktop::instance`, `reach_desktop_agent_deliver` (`src-tauri/src/mcp/a2a.rs:L380-L414`), and `serve_agent_deliver` (`src-tauri/src/desktop/mod.rs:L711-L729`) were gated behind `#[cfg(target_os = "macos")]` even though `local_socket::bind_private` and `local_socket::peer_uid` (`src-tauri/src/local_socket.rs:L42-L78`) already supported Linux, BSD, and macOS Unix sockets (`SO_PEERCRED` / `getpeereid`).
3. **4-hour stall blind spot and missing drift detection:** `agent_bus` enforced only a 4-hour `LANE_CLAIM_TTL_MS` (`src-tauri/src/engine/agent_bus.rs:L60`), and `CampaignDagSupervisor` (`src-tauri/src/campaigns/dag.rs:L426-L718`) enforced topological gating and `max_concurrency` without detecting stale heartbeats, consecutive retry loops, rolling file-hash edit oscillations, or out-of-cone scope drift.

## 2. Literature Grounding

This study is grounded in **CoAgent (`arXiv:2606.15376v1`, Lyu et al., 2026)**, which demonstrates that proactive, concise advisory push notifications on shared-state writes achieve a **1.4× speedup** within **5% of serial correctness** at **1.15× token cost** across 10 contended multi-agent workloads—compared to a **13% pass rate** for uncoordinated parallel execution. Study 008 adapts this principle to Waylode's local-first plain-Git architecture without remote build farms or paid LLM-as-a-judge drift classifiers.

## 3. Falsifiable Hypothesis and Refutation Criteria

### Hypothesis

Lifting `Request::AgentDeliver` to cross-platform Unix transport with explicit mailbox fallback, pushing deduplicated collision advisories behind a double-gated research flag, and running a deterministic watchdog in `agent_bus` and `CampaignDagSupervisor` will catch **>80%** of injected conflicts and stalls within **60 seconds** at **<1.2×** token overhead.

### Pre-Registered Refutation Thresholds

| Criterion | Pass Threshold | Refutation Condition (`drop` / redesign) |
| --- | --- | --- |
| Median advisory delivery latency (`n >= 5` runs) | `<= 5,000 ms` (`<= 5.0 s`) | `> 5.0 s` median delivery latency |
| False-positive advisory rate on disjoint lanes | `<= 10.0%` | `> 10.0%` false-positive advisories |
| Token overhead on contended multi-agent runs | `<= 1.25x` (target `< 1.20x`) | `> 1.25x` token overhead |
| Collisions caught before landing vs pull-only baseline | `>= +20.0 pp` | `< +20.0 pp` improvement over pull-only baseline |
| Watchdog stall/drift detection window | `<= 60 s` (2 heartbeat windows vs 4h TTL) | `> 60 s` or non-deterministic findings |
| Security, plain-Git & build-contract safety | `0700`/`0600` perms, `DEFAULT_MAX_HOPS = 6`, zero working-tree/ref writes, zero `Cargo.lock` diff, `headless-build-contract.test.ts` green | Any security regression, ref mutation, or headless contract failure |

## 4. Prototype Architecture and Guardrails

- **Cross-Platform `AgentDeliver` (unconditional improvement):** `desktop::instance`, `reach_desktop_agent_deliver`, `serve_agent_deliver`, and their helpers are lifted from `#[cfg(target_os = "macos")]` to `#[cfg(unix)]` using `local_socket::bind_private` (`0700`/`0600` + `SO_PEERCRED`/`getpeereid` UID verification) and repository trust re-verification (`repository_trust::require`). Non-Unix hosts and headless sessions without a live desktop owner fall back explicitly to `agent_mailbox::Mailbox::deposit_peer_or_overflow` via `deliver_agent_or_mailbox_fallback`.
- **Double-Gating:** All proactive push and watchdog prototype code compiles only under `--features research-push-watchdog` (off in both default `gui` and `--no-default-features` builds, zero new crates in `Cargo.lock`) and refuses execution at runtime unless `WAYLODE_RESEARCH_PUSH_WATCHDOG=1` is set (`require_runtime_flag`).
- **Bounded, Debounced Collision Push Coordinator (`push_coordinator.rs`):** Invokes `scan_parallel_agent_radar` on claim mutations, dirty-worktree heartbeats, or configurable ticks; debounces bursts (`debounce_ms`); deduplicates across all 3 radar layers (claim overlaps, 1-hop CSR semantic overlaps, quarantined ODB merge conflicts) by `(lane_pair, conflict_key, revision_fingerprint)` persisted atomically under `<git-common-dir>/gitpulse/lanes/push_watchdog_state.json`; enforces `max_advisories_per_tick` and `DEFAULT_MAX_HOPS = 6`; and delivers advisories via `agent_bus` + `agent_mailbox` + `AgentDeliver`.
- **Deterministic Drift Watchdog (`watchdog.rs`, `agent_bus.rs`, `campaigns/dag.rs`):** Uses `BTreeMap`/`BTreeSet` exclusively for bit-for-bit deterministic evaluation across four detectors:
  1. `StaleHeartbeat`: heartbeat age `> 60,000 ms` (2 × `PEER_HEARTBEAT_WRITE_MIN_MS`, 240× faster than `LANE_CLAIM_TTL_MS`).
  2. `RetryLoop`: consecutive failing retries `>= 3` (reset on success).
  3. `EditOscillation`: rolling per-file content hash ping-pong (`A -> B -> A`, `A != B`, coalescing identical saves).
  4. `ScopeDrift`: file edits outside declared `claimed_files`/`sparse_cone` (in `agent_bus`) or `lease_scopes` (in `CampaignDagSupervisor`).
  When `pause_on_trip` is enabled in `CampaignDagSupervisor`, tripped nodes release write leases on `CampaignController`, transition to `NodeStatus::Blocked` with a structured `[watchdog]` reason, and emit `"watchdog_finding"` + `"watchdog_node_paused"` bulletin entries—without mutating any working tree or Git ref.

## 5. Reproducible Benchmark Results

### Methodology

Executed via the standalone headless CLI harness with interleaved min-of-5 runs across **10, 50, and 100 concurrent Git branches** in isolated temporary repositories (zero mutations to `/app/GitPulse`), pairing contended lanes (20% overlapping file claims) with disjoint lanes (80% non-overlapping claims) and injected watchdog anomalies (stale heartbeats, 3-retry loops, `A -> B -> A` file-hash oscillations, and out-of-cone edits):

```bash
WAYLODE_RESEARCH_PUSH_WATCHDOG=1 cargo run --manifest-path src-tauri/Cargo.toml \
  --no-default-features --features research-push-watchdog \
  --example waylode-push-watchdog -- --runs 5 --format markdown
```

### Timing Noise Floor (`n = 5` runs)

- Median: **`0.000030 ms`** (`30 ns`)
- IQR (`Q3 - Q1`): **`0.000004 ms`** (`4 ns`)
- Min / Max: `0.000028 ms` / `0.000189 ms`

### Interleaved Min-of-5 Benchmark Table (unoptimized dev build, Linux x86_64)

| Branches | Contended Pairs | Disjoint Lanes | Pull-Only Caught | Push Caught | Gain (pp) | False Positives | Token Overhead | Advisory Min (ms) | Advisory Median (ms) | Advisory IQR (ms) | Watchdog Median (ms) | Stall Window (s vs 14400s TTL) | CPU Delta (ms) | Peak RSS (MiB) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 1 | 8 | 0.0% | 100.0% | **+100.0 pp** | 0.0% | **1.0062x** | 54.847 | **58.859** | 0.523 | 2.337 | 60.0s (240x faster) | 75.46 | 129.9 |
| 50 | 5 | 40 | 0.0% | 100.0% | **+100.0 pp** | 0.0% | **1.0062x** | 209.786 | **220.054** | 21.651 | 6.947 | 60.0s (240x faster) | 254.96 | 129.9 |
| 100 | 6 | 52 | 0.0% | 100.0% | **+100.0 pp** | 0.0% | **1.0062x** | 259.919 | **264.420** | 24.034 | 8.216 | 60.0s (240x faster) | 314.00 | 129.9 |

### Evaluation Against Refutation Criteria

1. **Median advisory delivery latency (`<= 5,000 ms`):** **PASS** — `58.9 ms` at 10 branches, `220.1 ms` at 50 branches, and `264.4 ms` at 100 branches (**18.9×–84.9× faster** than the 5-second ceiling even in unoptimized debug builds).
2. **False-positive advisory rate (`<= 10.0%`):** **PASS** — `0.0%` false advisories across 8, 40, and 52 disjoint lanes.
3. **Token overhead (`<= 1.25x`):** **PASS** — `1.0062x` (~0.62% overhead for concise deduplicated advisories), well under both the 1.20x hypothesis target and the 1.25x refutation ceiling.
4. **Collisions caught before landing (`>= +20.0 pp`):** **PASS** — `+100.0 pp` over pull-only baseline (100.0% vs 0.0% proactive pre-landing coverage).
5. **Deterministic watchdog detection (`<= 60 s`):** **PASS** — flags stale heartbeats, retry loops, file-hash oscillations, and out-of-cone edits in `2.3–8.2 ms` evaluation time after 2 heartbeat windows (`60.0 s` vs `14,400 s` `LANE_CLAIM_TTL_MS`, **240× faster**).
6. **Safety & Build Contracts:** **PASS** — `git diff src-tauri/Cargo.lock` is empty; `scripts/headless-build-contract.test.ts` passed 20/20; default and `--no-default-features` builds compile cleanly with zero prototype symbols when `research-push-watchdog` is disabled; zero mutations to working trees or Git refs.

## 6. Decision: `iterate`

We record an explicit **`iterate`** decision for the Study 008 prototype (while shipping cross-platform Unix `AgentDeliver` immediately):

- **Why not `drop`:** Every falsifiable metric passed with wide margin (`58.9–264.4 ms` advisory delivery vs `5,000 ms` budget; `0.0%` false-positive rate; `1.0062x` token overhead; `+100.0 pp` proactive collision detection; `2.3–8.2 ms` deterministic watchdog evaluation; zero external dependencies and zero repository mutations).
- **Why `iterate` before default-on production `adopt`:**
  1. **Live multi-agent trajectory validation:** This study validated deterministic push delivery, deduplication, and watchdog detection on synthetic contended branch workloads up to 100 branches. Before enabling by default in `wayloded` and `waylode-mcp`, run 20+ live multi-agent sessions (Claude + Codex / Antigravity) under `WAYLODE_RESEARCH_PUSH_WATCHDOG=1` to measure real-world agent compliance with pushed advisories and tune `debounce_ms` and `max_advisories_per_tick`.
  2. **File-watcher integration for `DirtyHeartbeat`:** Wire `CollisionPushCoordinator::poll_once(PushTrigger::DirtyHeartbeat, ...)` into the existing worktree filesystem watcher with backpressure so overlapping edits trigger pushes automatically without periodic polling overhead when all worktrees are idle.
  3. **Campaign resume ergonomics:** Add an explicit `resume_watchdog_paused_node` transition in `CampaignDagSupervisor` so operators or stewards can acknowledge a watchdog finding and re-acquire leases cleanly after resolving drift.
