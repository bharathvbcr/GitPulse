# Study 008: Cross-Platform AgentDeliver, Consolidated Drift Watchdog, and Proactive Collision Push Soak Pipeline

- **Status:** Complete (consolidated; ready for 20-campaign opt-in soak)
- **Decision:** **`iterate`** (ship cross-platform Unix `Request::AgentDeliver` live wakeups immediately; keep the consolidated deterministic drift watchdog and bounded proactive collision push coordinator double-gated behind `research-watchdog` + `WAYLODE_RESEARCH_WATCHDOG=1` pending >= 20 live multi-agent soak campaigns before any default-build promotion)
- **Feature Gate:**
  - Compile-time Cargo feature: `research-watchdog` (disabled in both `default = ["gui"]` and `--no-default-features` headless builds; zero new crates in `src-tauri/Cargo.lock`)
  - Runtime environment guard: `WAYLODE_RESEARCH_WATCHDOG=1`
  - Optional soak sub-toggle: `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1` (disables proactive collision push advisories while keeping deterministic drift detection active)
- **Consolidated Prototype Surface:**
  - `src-tauri/src/engine/research_watchdog/` (`mod.rs`, `oscillation.rs`, `scope.rs`, `watchdog.rs`, `push_coordinator.rs`)
  - `src-tauri/src/engine/agent_bus.rs` (`agent_bus::watchdog`, canonical schema v2 `watchdog.json` with legacy migration)
  - `src-tauri/src/campaigns/dag.rs` (`CampaignDagSupervisor`: unified telemetry, `sweep_watchdog`, optional pause, and `resume_watchdog_paused_node`)
  - `src-tauri/src/bin/wayloded.rs` (opt-in periodic bounded watchdog sweep + collision push tick per active repository cycle)
  - `src-tauri/src/bin/waylode-mcp.rs`, `src-tauri/src/mcp/mod.rs`, `src-tauri/src/mcp/a2a.rs` (debounced claim-mutation push triggers + read-only `waylode_watchdog_status` tool)
  - `src-tauri/examples/waylode-watchdog.rs`, `src-tauri/tests/research_watchdog.rs`, `src-tauri/tests/unix_agent_deliver.rs`
- **Superseded Provenance:** Reconciles and supersedes two earlier parallel Study 008 reports that had been merged independently with conflicting `008-` filenames, Cargo features, and `watchdog.json` schemas:
  1. `docs/research/008-proactive-collision-push-and-drift-watchdog.md` (PR #2093, commit `db6e40f0a`, feature `research-push-watchdog`, `WAYLODE_RESEARCH_PUSH_WATCHDOG=1`, map-based `watchdog.json`, single-revert `A -> B -> A` oscillation check).
  2. `docs/research/008-cross-platform-deliver-and-drift-watchdog.md` (PR #2099, commit `b4c85f887`, feature `research-drift-watchdog`, `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1`, array-based `watchdog.json`, revert-safe `min_revisits = 2` `A -> B -> A -> B` oscillation check).

## 1. Problem Statement

Parallel coding agents running across sibling Git worktrees in Waylode suffered from three structural coordination gaps:

1. **macOS-only live wakeups:** Desktop A2A wake delivery through `desktop::instance::Request::AgentDeliver` was gated behind `#[cfg(target_os = "macos")]` even though `local_socket.rs` already implements `0700`/`0600` private Unix sockets with `SO_PEERCRED`/`getpeereid` peer UID checks across Linux, BSD, and macOS.
2. **Multi-hour silent stalls and undetected drift:** `agent_bus` enforced only a 4-hour `LANE_CLAIM_TTL_MS`, and `CampaignDagSupervisor` lacked deterministic detection for stale heartbeats, failing retry loops, oscillating file edits, or edits outside declared `sparse_cone` / `lease_scopes`.
3. **Pull-only collision radar:** `scan_parallel_agent_radar` was invoked only on explicit pull requests (`waylode_worktree_radar`, `waylode://radar`), leaving concurrent agents without proactive advisory warnings on shared-state writes.

Following PR #2093 and PR #2099, two parallel Study 008 prototypes existed simultaneously, writing incompatible JSON structures (`Vec` vs `BTreeMap`) to `<git-common-dir>/gitpulse/lanes/watchdog.json`, applying conflicting oscillation rules (`A -> B -> A` vs `A -> B -> A -> B`), duplicating `CampaignDagSupervisor` hooks, and lacking live wiring in `wayloded` and `waylode-mcp`. This consolidation resolves those conflicts so operators can execute the 20-campaign opt-in soak validation cleanly.

## 2. Literature Grounding

- **CoAgent (`arXiv:2606.15376v1`, Lyu et al., 2026)** demonstrates that proactive, concise advisory push notifications on shared-state writes achieve a **1.4× speedup** within **5% of serial correctness** at **1.15× token cost** across 10 contended multi-agent workloads, compared to a **13%** pass rate for uncoordinated execution.
- Waylode adapts this principle to a strictly local-first, plain-Git architecture: deterministic, zero-LLM-cost stall/drift detection paired with bounded, deduplicated collision push advisories, both off by default and independently toggleable during soak validation (`WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1`).

## 3. Consolidated Architecture and Guardrails

1. **Single Double-Gate (`research-watchdog` + `WAYLODE_RESEARCH_WATCHDOG=1`):**
   - Compiled only when `--features research-watchdog` is enabled; both `default = ["gui"]` and `--no-default-features` builds link zero prototype symbols and keep `src-tauri/Cargo.lock` untouched.
   - Refuses execution at runtime unless `WAYLODE_RESEARCH_WATCHDOG=1`. Setting `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1` disables proactive collision push while keeping deterministic drift detection active.
2. **Revert-Safe Deterministic Watchdog (`research_watchdog::watchdog`, `oscillation`, `scope`):**
   - Uses `BTreeMap`/`BTreeSet` exclusively for bit-for-bit deterministic evaluation across four rules:
     1. `StaleHeartbeat`: `now_ms - last_heartbeat_ms >= 60_000` (240× faster than 4-hour `LANE_CLAIM_TTL_MS`).
     2. `RetryLoop`: `consecutive_retries >= 3` (reset on success).
     3. `EditOscillation`: standardized on the revert-safe `min_revisits = 2` (`A -> B -> A -> B`) algorithm with `hash_window_size = 8` and consecutive-duplicate coalescing, so a single intentional revert (`A -> B -> A`) produces **0 false positives**.
     4. `ScopeDrift`: strict repo-relative path normalization (rejecting `..`, absolute paths, drive-qualified paths, NUL bytes) checked against `sparse_cone` / `claimed_files` / `lease_scopes`.
3. **Canonical Schema-Versioned `watchdog.json` (`agent_bus::watchdog`, `schema_version = 2`):**
   - Stores `{ "schema_version": 2, "lanes": BTreeMap<String, LaneWatchdogTelemetry>, "emitted_fingerprints": BTreeMap<String, u64> }` atomically with `0600` permissions under `.bus.lock`.
   - `load_store_from_bytes` safely migrates legacy PR #2099 array-format and PR #2093 map-format `watchdog.json` files without failing JSON deserialization, and handles unknown/corrupt files safely.
   - `read_status` is strictly read-only (zero writes to `watchdog.json`, zero working-tree mutations, zero Git-ref writes).
4. **Unified `CampaignDagSupervisor` (`campaigns/dag.rs`):**
   - Single feature-gated API: `record_node_heartbeat`, `record_node_retry`, `record_node_file_edit`, `sweep_watchdog` (with optional `pause_on_trip` lease release + `"watchdog_finding"` / `"watchdog_node_paused"` bulletin entries), `is_node_watchdog_paused`, and `resume_watchdog_paused_node` (fail-closed lease re-acquisition + `"watchdog_node_resumed"` bulletin entry).
5. **Live Opt-In Binary Wiring (`wayloded`, `waylode-mcp`, `mcp/a2a.rs`):**
   - `wayloded`: on each active repository cycle, when `WAYLODE_RESEARCH_WATCHDOG=1`, verifies `repository_trust::require`, runs bounded `agent_bus::watchdog::read_status` + `emit_advisories`, and (unless `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1`) runs a bounded `CollisionPushCoordinator::poll_once(PushTrigger::Tick, now_ms)`. Completely inactive when the env var is unset.
   - `waylode-mcp` / `mcp/mod.rs` / `mcp/a2a.rs`: triggers debounced `CollisionPushCoordinator::poll_once(PushTrigger::ClaimMutation, now_ms)` on claim mutations (`waylode_worktree_claim`, `waylode_kickoff_agent`, `waylode_agent_register`) via `deliver_agent_or_mailbox_fallback` (`0700`/`0600`, peer UID checks, repo trust, `DEFAULT_MAX_HOPS = 6`), and exposes strictly read-only `waylode_watchdog_status` when `WAYLODE_RESEARCH_WATCHDOG=1`. Pull-only `waylode_worktree_radar` and `waylode://radar` remain unchanged.

## 4. Historical Preregistered Benchmark Records (Superseded Prototypes)

The following frozen benchmark results from the superseded PR #2099 and PR #2093 prototypes are preserved verbatim for provenance; both passed all preregistered synthetic thresholds:

### A. Superseded PR #2099 Drift Watchdog Sweep (`research-drift-watchdog`, Linux x86_64, `N = 9` interleaved rounds)

| Concurrent Branches | Baseline TTL-Only Min (ms) | Watchdog Min (ms) | Watchdog Median (ms) | Watchdog Flagged | Normal False Positives (incl. single revert) | Budget (`< 50 ms`) |
| ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10 | 0.0005 | **0.0938** | 0.0965 | 4/10 (100%) | 0/10 (0.00%) | **PASS** |
| 50 | 0.0008 | **0.4541** | 0.5023 | 20/50 (100%) | 0/50 (0.00%) | **PASS** |
| 100 | 0.0015 | **0.9514** | 0.9614 | 40/100 (100%) | 0/100 (0.00%) | **PASS** |

### B. Superseded PR #2093 Collision Push & Watchdog (`research-push-watchdog`, Linux x86_64, `N = 5` interleaved rounds)

| Branches | Contended Pairs | Disjoint Lanes | Pull-Only Caught | Push Caught | Gain (pp) | False Positives | Token Overhead | Advisory Median (ms) | Watchdog Median (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 1 | 8 | 0.0% | 100.0% | **+100.0 pp** | 0.0% | **1.0062x** | **58.859** | 2.337 |
| 50 | 5 | 40 | 0.0% | 100.0% | **+100.0 pp** | 0.0% | **1.0062x** | **220.054** | 6.947 |
| 100 | 6 | 52 | 0.0% | 100.0% | **+100.0 pp** | 0.0% | **1.0062x** | **264.420** | 8.216 |

## 5. Opt-In 20-Campaign Soak-Test Plan (Decision: `iterate`)

Before proposing default-build promotion in a future PR (requiring explicit owner approval):

1. **Build:** `cargo build --manifest-path src-tauri/Cargo.toml --no-default-features --features research-watchdog --locked --bin wayloded --bin waylode-mcp`
2. **Run:** Execute `>= 20` live multi-agent campaigns with `WAYLODE_RESEARCH_WATCHDOG=1` (and at least 5 control campaigns with `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1` to isolate drift detection from collision push overhead).
3. **Graduation Criteria:**
   - Zero `watchdog.json` deserialization errors across restarts, feature toggles, and legacy upgrades.
   - Empirical false-positive rate `<= 5.0%` on normal multi-step edits (including single intentional reverts `A -> B -> A` and long compile/test steps).
   - Advisory token overhead `<= 1.20x` and spurious turn-interruption rate `<= 10.0%`.
   - Zero working-tree mutations, zero Git-ref writes, and zero security regressions (`0700`/`0600` perms, peer UID checks, repository trust, `DEFAULT_MAX_HOPS = 6`).

## 6. Boundary with Study 009

- **Study 008 (this study)** owns: cross-platform Unix `AgentDeliver`, the consolidated double-gated deterministic drift watchdog + bounded debounced collision push coordinator (`research-watchdog` + `WAYLODE_RESEARCH_WATCHDOG=1`), canonical schema v2 `watchdog.json`, and the live opt-in soak pipeline in `wayloded` and `waylode-mcp`.
- **Study 009** begins *after* Study 008's 20-campaign soak data is collected, and owns: (a) empirical evaluation of default-on promotion thresholds and tuning (`stale_heartbeat_ms`, `debounce_ms`, `max_advisories_per_tick`), (b) event-driven filesystem-watcher integration for `DirtyHeartbeat` push triggers with backpressure, and (c) any higher-level adaptive/policy-driven multi-agent scheduling beyond Study 008's deterministic rules.
