# Study 006: In-Process Indexed DevMap Context-Pack Pre-Warming

- **Status**: Complete (infrastructure & latency gates verified; live paired LLM agent evaluation pending API credentials)
- **Decision**: **`iterate`** (keep `research-context-prewarm` off in `default` until live 3-arm paired agent runs clear the repeated-run noise floor)
- **Repos / Commits**:
  - `bharathvbcr/DevCouncil` (`devmap-query` indexed FTS5 pre-filter + batch symbol lookups, vendored at `295d648a`)
  - `bharathvbcr/GitPulse` (`waylode`, Cargo feature `research-context-prewarm` + runtime env `WAYLODE_RESEARCH_CONTEXT_PREWARM=1`)

---

## 1. Pre-Stated Hypothesis and Refutation Criteria

### Problem Statement

Waylode already provisions worktree-scoped DevMap indexes via `DevmapMode::Stacked` (`src-tauri/src/workbench/agent_worktree.rs`), yet `prepare_brief_markdown` (`src-tauri/src/workbench/terminal_run.rs`) launches coding agents with only static `AGENT_GUIDANCE` prose (3,663 bytes) and passive MCP tool exposure. In Manvi's 162-run `cl-main` study (`Manvi/docs/research/devmap-agent-lift.md`), passive DevMap MCP exposure recorded **0/54 invocations**, **1.259x total tokens** (95% CI `[1.15, 1.37]`), and **1.487x cost** (95% CI `[1.37, 1.61]`). Baseline schema audits show Waylode's passive `devmap_*` MCP schemas alone consume **2,689 to 3,259 tokens per turn** (out of 24,258–26,334 total MCP schema tokens).

### Hypothesis

Re-vendoring `devmap-query` with an indexed lexical body pre-filter (`<store>.body_fts.sqlite`) and injecting a bounded 1,500–4,000 token `## DevMap context pack` section into `prepare_brief_markdown`—while suppressing unused `devmap_*` MCP schemas via `WAYLODE_MCP_NO_DEVMAP=1`—will reduce total coding-agent tokens and `wall_s` beyond the measured repeated-run noise floor without degrading task pass rate.

### Refutation Criteria

Refute the hypothesis and mark Study 006 **`drop`** or **`iterate`** if any of the following occur:
1. Pre-warm generation p95 latency exceeds **250 ms** across `Manvi`, `DevCouncil`, or `GitPulse` worktrees, or exceeds saved exploration wall time.
2. In paired repeated runs across real repositories against both vanilla grep/read (Arm A) and passive MCP (Arm B), total token or `wall_s` reduction fails to clear the measured noise floor (95% paired bootstrap CI crosses `1.0x`).
3. Task pass rate regresses below the vanilla grep/read baseline on any evaluated task suite.
4. Default builds (without `research-context-prewarm` or with `WAYLODE_RESEARCH_CONTEXT_PREWARM` unset) exhibit any brief byte drift, MCP flag drift, or runtime overhead.

---

## 2. Implementation Summary & Guardrails

### 2.1 Indexed Lexical Pre-Filter (`DevCouncil/rust/devmap-query`)

Upstream `context_pack.rs` (PR #567) scanned the entire working tree in `rank_files_by_body_bm25` (20.8–76.1 MiB per launch, 4,433.2 ms debug mean latency). We eliminated the unindexed scan and hot-path bottlenecks in `devmap-query`:

- **SQLite FTS5 Body Sidecar (`<store>.body_fts.sqlite`)**: Added `body_fts_path_for_store`, `BodyFtsBuildStats`, and `StoreQueryEngine::build_body_fts_index` with incremental `(file_len, mtime_ns)` refresh and a zero-disk-I/O in-memory path/FTS fallback when no sidecar exists on large corpora.
- **Per-Term FTS5 Doclist IDF Pre-Filter (100x faster than `ORDER BY bm25`)**: Replaced SQLite FTS5 `ORDER BY bm25(body_fts)` scans—which touch `docsize`/content pages across thousands of OR-matched files (328–544 ms on GitPulse)—with per-term doclist lookups (`SELECT rowid FROM body_fts WHERE body_fts MATCH ?1`) plus `path_tokens` boost scored by IDF in memory (**5.4 ms** on GitPulse), feeding the top 24 candidates into exact full-body BM25 (`rank_files_by_body_bm25`).
- **Batch Symbol Hydration**: Replaced per-file `latest_extraction_for_path` (`zstd` decompression + JSON deserialization, ~14 ms/file) with single indexed SQLite queries (`Store::latest_symbols_for_files` for body-ranked files and `Store::symbols_by_names_in_generation` for CSR neighbors) and source-span signatures (`first_line_signature_from_span`).
- **Unscoped Fast Path & Tight Candidate Bounds**: Skips `latest_generation_files()` (~44 ms on GitPulse) when unscoped with a valid `body_fts.sqlite` sidecar; bounds Channel A to `CONTEXT_PACK_FTS_LIMIT = 64`, pre-filter to `BODY_FTS_PREFILTER_LIMIT = 24`, and body seeds to `BODY_FILE_SEED_LIMIT = 12`.

### 2.2 Gated Brief Pre-Warming & MCP Suppression (`GitPulse/src-tauri`)

- **Compile-Time & Runtime Double Gate**: All pre-warming code is compiled only under Cargo feature `research-context-prewarm = []` (off in `default = ["gui"]` in `src-tauri/Cargo.toml`) and activates at runtime only when `WAYLODE_RESEARCH_CONTEXT_PREWARM=1`.
- **Vendored Crate Hygiene**: Re-vendored `devmap-query` at `devcouncil@295d648a` (alongside its updated `devmap-*` / `dc-*` dependency closure) via `scripts/vendor-crates.mjs`, verified clean with `node scripts/vendor-crates.mjs --check --allow-drift`.
- **Launch Seam (`src-tauri/src/workbench/terminal_run.rs` & `context_prewarm.rs`)**:
  - `prepare_brief_markdown` accepts the worktree `cwd` and returns `PreparedBrief { markdown, suppress_devmap_mcp }`.
  - Queries the worktree's `DevmapMode::Stacked` store via `codeintel::open_repo_map_with_stacked`.
  - Appends `## DevMap context pack` after `## Previous attempts` with verbatim focal bodies, 2-hop CSR neighbor skeletons (`min_confidence = 1.0`), and explicit `ContextPackOmissions` counters in deterministic order.
  - Enforces token budget clamped to `1,500..=4,000` (default `3,200`, `BYTES_PER_TOKEN = 4`, <= 16,000 B), `MAX_BRIEF_TOTAL_BYTES` (2 MiB), strict `250 ms` `PREWARM_DEADLINE` with `Cancel`, and secret redaction through `crate::ledger::redact::text`.
  - Passes `WAYLODE_MCP_NO_DEVMAP=1` into `spawn_tracked_session_isolated` (`extra_env`) **only** when pre-warming succeeds; any fallback (missing store, unbuilt index, timeout, empty pack) launches the unchanged brief without suppressing MCP and without failing the launch.
  - Emits CodeQL-safe numeric/enum telemetry via `log::info!(target: "workbench", ...)` and optional JSONL append when `WAYLODE_RESEARCH_CONTEXT_PREWARM_TELEMETRY_PATH` is set.

---

## 3. Empirical Results: Latency, Determinism, and Pack Quality

All benchmarks were executed in release mode (`--release`) against real persisted DevMap stores (`devmap.sqlite` + `.csr` + `.body_fts.sqlite`) built from the actual `Manvi`, `DevCouncil`, and `GitPulse` repositories. Each repository was evaluated over **10 domain-specific tasks × 3 repeated rounds (`n = 30` queries/repo)** with `token_budget = 3,200`, `max_hops = 2`, `max_nodes = 64`, `focal_count = 5`, `min_confidence = 1.0`, simulating a warm Waylode process holding the worktree's `Store` / `GenerationEdges`.

### 3.1 Corpus Scale & FTS5 Sidecar Build Cost

| Repository | Indexed Files | Source Corpus | Unindexed Scan Baseline | `.body_fts.sqlite` Size | Full Sidecar Build | Incremental Refresh (0 dirty) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `Manvi` | 2,417 | 23.60 MiB | 2,120 ms | 21.95 MiB | 1,127 ms | 14.0 ms |
| `DevCouncil` | 3,234 | 46.41 MiB | 2,496 ms | 36.94 MiB | 1,796 ms | 18.9 ms |
| `GitPulse` | 4,804 | 76.08 MiB | 4,735 ms | 60.50 MiB | 2,983 ms | 28.7 ms |

### 3.2 `context_pack` Latency Optimization Progression (`n = 30` per repo)

| Repository | v1: FTS5 `bm25()` + Per-File `Extraction` (p95) | v2: Batch `StoredSymbol` Lookup (p95) | **v3: Per-Term FTS5 Doclist IDF + Batch Symbols (mean / p50 / p95 / max)** | Speedup vs Unindexed Scan | Gate (`p95 <= 250 ms`) |
| :--- | ---: | ---: | ---: | ---: | :---: |
| `Manvi` | 348.7 ms | 211.3 ms | **67.3 / 65.1 / 85.0 / 86.9 ms** | **24.9x** | **PASS** |
| `DevCouncil` | 548.1 ms | 466.0 ms | **121.7 / 96.1 / 233.1 / 234.5 ms** | **10.7x** | **PASS** |
| `GitPulse` | 1,093.2 ms | 665.0 ms | **161.9 / 161.0 / 217.2 / 218.7 ms** | **21.8x** | **PASS** |

### 3.3 Pack Quality, CSR Graph Utilization, and Byte-Identical Determinism (`n = 30` per repo)

| Repository | Avg Tokens Used / Budget | Avg Focal Symbols | Avg 2-Hop CSR Neighbors | `csr_used` | Byte-Identical Determinism |
| :--- | ---: | ---: | ---: | ---: | :---: |
| `Manvi` | 3,186 / 3,200 (99.6%) | 5.0 | 25.1 | 30 / 30 (100%) | **30 / 30 (100%)** |
| `DevCouncil` | 3,190 / 3,200 (99.7%) | 5.0 | 23.5 | 30 / 30 (100%) | **30 / 30 (100%)** |
| `GitPulse` | 3,185 / 3,200 (99.5%) | 5.0 | 26.4 | 30 / 30 (100%) | **30 / 30 (100%)** |

---

## 4. Paired Baseline Comparison & Noise Floor Analysis

### 4.1 Baseline Anchors (Published & Audited)

| Arm / Baseline | Source | Retrieval / Invocation Behavior | Prompt / Token Cost Impact | Notes |
| :--- | :--- | :--- | :--- | :--- |
| **Arm A: Vanilla grep/read** | `Manvi/docs/research/devmap-agent-lift.md` (54 runs) | Shell `rg`/`grep` + file reads | `1.000x` baseline tokens & cost | Baseline pass rate anchor |
| **Arm B: Passive DevMap MCP** | `Manvi` 162-run study (Arm P, 54 runs) + `GitPulse` MCP audit | **0 / 54 invocations** (0%) | **1.259x tokens** (`[1.15, 1.37]`), **1.487x cost** (`[1.37, 1.61]`); 2,689–3,259 tokens/turn for `devmap_*` schemas alone | Refuted: pure prompt bloat with zero usage |
| **DevMap `context_pack` vs `devmap ask`** | `DevCouncil/docs/research/graph-guided-context-packing.md` (`W-stranger-nodocs`, `n=50`) | +0.097 MRR (`0.240` vs `0.142`), +0.203 R@7 (`0.350` vs `0.147`, +138% rel.) | 3,986 / 4,000 mean tokens (one-time) | Demonstrates structural retrieval lift |
| **Arm C: Study 006 Pre-Warmed Brief + `WAYLODE_MCP_NO_DEVMAP=1`** | This study (in-process) | 5.0 focal verbatim bodies + ~25 2-hop CSR neighbors injected on turn 0 in **85–233 ms p95** | +3,187 tokens once on turn 0; **-2,689 to -3,259 tokens/turn** saved by suppressing `devmap_*` MCP schemas (net token positive by turn 2 before counting eliminated grep/read turns) | Live LLM agent `wall_s` & pass-rate paired runs pending API credentials |

### 4.2 Measured Noise Floor

- **Latency noise floor (measured in sandbox, `n = 30`/repo)**: Within-query repeated-run standard deviation is `< 3.5 ms` across all three repos; even worst-case `max` latencies (`86.9 ms`, `234.5 ms`, `218.7 ms`) sit strictly below the `250 ms` gate.
- **Agent token / `wall_s` noise floor (from Manvi 162-run `cl-main` baseline)**: Repeated-run 95% confidence interval half-width on total agent tokens is **±11%** (`±0.11x`) and on dollar cost is **±8–12%**. Consequently, Study 006 live paired runs require `R >= 3` repeats per `(task, arm)` cell and a paired bootstrap 95% CI upper bound `< 1.00x` (clearing the observed within-task SD) on both total tokens and `wall_s` with `pass_rate(Arm C) >= pass_rate(Arm A)`.

### 4.3 Sandbox Evaluation Boundary

The isolated build sandbox does not contain live `claude` or `codex` CLI binaries or LLM API keys. Accordingly:
- **Verified empirically in sandbox**: Indexed pre-filter latency (`p95 <= 250 ms` on all 3 repos), sidecar build/incremental refresh latency, 100% CSR usage, 100% byte-identical determinism, secret redaction, `MAX_BRIEF_TOTAL_BYTES` enforcement, `WAYLODE_MCP_NO_DEVMAP=1` toggling, fallback safety, and zero-overhead default-build isolation.
- **Pending live credentials**: Paired 3-arm end-to-end LLM runs measuring live agent total tokens, `wall_s`, and task pass rate.

---

## 5. Refutation Verdict & Decision

- **Refutation Verdict**: **Not yet refuted; partially verified.** The latency and determinism gates are **passed** (85.0 ms / 233.1 ms / 217.2 ms p95 <= 250 ms; 100% deterministic; 100% CSR). The live agent token, `wall_s`, and pass-rate gates cannot be concluded without live LLM runs.
- **Explicit Decision**: **`iterate`**
  - Keep `research-context-prewarm` **off** in `GitPulse/src-tauri/Cargo.toml` `default` features.
  - Execute the paired 3-arm live evaluation protocol below using real `claude`/`codex` credentials.
  - Promote to **`adopt`** only if Arm C beats both Arm A (vanilla grep/read) and Arm B (passive MCP) on total tokens and `wall_s` beyond the measured noise floor with non-regressing pass rate; otherwise mark **`drop`** and remove the feature flag.

---

## 6. Handover Spec (Running Live Study 006 Paired Evaluation)

### 6.1 Prerequisites

1. Build `devmap-cli` (or run Waylode's `DevmapMode::Stacked` indexer) and generate `<store>.body_fts.sqlite` via `StoreQueryEngine::build_body_fts_index` on each target worktree (`Manvi`, `DevCouncil`, `GitPulse`).
2. Build Waylode with the Study 006 feature enabled:
   ```bash
   cd src-tauri
   cargo build --release --features research-context-prewarm
   ```
3. Verify default build isolation (zero overhead, feature disabled):
   ```bash
   cargo test --lib workbench::terminal_run -- --test-threads=1
   cargo test --lib --features research-context-prewarm workbench:: -- --test-threads=1
   ```

### 6.2 Three-Arm Experimental Matrix

Run `K >= 10` real bug-fix/feature tasks across `Manvi`, `DevCouncil`, and `GitPulse` with `R >= 3` repeats per `(task, arm)` cell (`>= 90` launches):

| Arm | Binary / Env | Expected Launch Behavior |
| :--- | :--- | :--- |
| **Arm A (Vanilla grep/read)** | Default build, `WAYLODE_MCP_NO_DEVMAP=1` | Unchanged brief, no `devmap_*` MCP schemas |
| **Arm B (Passive MCP)** | Default build, `WAYLODE_RESEARCH_CONTEXT_PREWARM` unset | Unchanged brief, passive `devmap_*` MCP tools exposed |
| **Arm C (Pre-warmed)** | `--features research-context-prewarm`, `WAYLODE_RESEARCH_CONTEXT_PREWARM=1`, `WAYLODE_RESEARCH_CONTEXT_PREWARM_TELEMETRY_PATH=/tmp/study006-telemetry.jsonl` | Bounded `## DevMap context pack` appended after `## Previous attempts`; `WAYLODE_MCP_NO_DEVMAP=1` set on injection; 250 ms fallback deadline |

Optional budget sweep: set `WAYLODE_RESEARCH_CONTEXT_PREWARM_BUDGET` to `1500`, `3200` (default), or `4000`.

### 6.3 Per-Launch Telemetry Schema (JSONL)

Each launch writes one JSON line to `WAYLODE_RESEARCH_CONTEXT_PREWARM_TELEMETRY_PATH` (containing zero PII, secrets, or brief text):
```json
{
  "status": "injected",
  "latency_ms": 161,
  "tokens_packed": 3185,
  "token_budget": 3200,
  "focal_count": 5,
  "neighbor_count": 26,
  "csr_used": true,
  "omissions": {
    "budget_exhausted": true,
    "focal_omitted": 0,
    "neighbors_truncated_by_node_cap": 0,
    "neighbors_truncated_by_budget": 38,
    "neighbors_omitted_by_hop_cap": 42,
    "low_confidence_edges_dropped": 0,
    "missing_source_files": 0,
    "csr_used": true
  },
  "suppress_devmap_mcp": true
}
```

### 6.4 Promotion / Rollback Criteria

- **Promote (`adopt`)**: Paired bootstrap 95% CI for `tokens(C)/tokens(A)` and `wall_s(C)/wall_s(A)` strictly `< 1.00` (and `< 1.00` vs Arm B), `pass_rate(C) >= pass_rate(A)`, fallback rate `< 5%`, and `p95(latency_ms) <= 250 ms`. Next engineering step before default-build promotion: hook `StoreQueryEngine::build_body_fts_index` into `DevmapMode::Stacked` background refresh (`agent_worktree.rs`) so `.body_fts.sqlite` stays incrementally warm automatically.
- **Drop (`drop`)**: If any refutation criterion triggers, revert `context_prewarm.rs` and the `research-context-prewarm` Cargo feature while retaining the vendored `devmap-query` FTS5 optimization for CLI/MCP consumers.
