# Research 001: Flagged `PreToolUse` Predictive Claim and Blast-Cone Advisory Gate

**Decision:** `iterate` (keep strictly gated behind `--features research-semantic-collision` and `WAYLODE_RESEARCH_HOOK_BLAST=1`; do **not** enable in default `waylode` or `waylode-hook` builds).

---

## 1. Executive Summary

Parallel coding agents editing disjoint files currently receive zero pre-edit warning from Waylode's `PreToolUse` hook (`src-tauri/src/hooks/mod.rs:L1214-L1330`), which checks only same-file uncommitted changes (`facts.others`) and same-file advisory `FileClaim` records (`src-tauri/src/insights/claims.rs:L107-L120`). Post-hoc textual checks (`diff-tree --name-only` path intersection and pairwise `git merge-tree` in `src-tauri/src/insights/merge_conflicts.rs`) are similarly blind to disjoint-file semantic breakages.

We implemented a double-gated prototype (`--features research-semantic-collision` + `WAYLODE_RESEARCH_HOOK_BLAST=1`) in `src-tauri/src/hooks/blast_advisory.rs` that, whenever `facts.others` is empty, reads live `Declared` and `Observed` claims from peer worktrees via `insights::claims::read_for_worktree`, runs a 1-hop `codeintel::blast::blast_report` (`at = Some(target)`, `depth = Some(1)`) capped to a strict 500 ms sub-budget inside `hooks::BUDGET` (5 s), intersects `CodeintelBlastFile` and `CodeintelBlastImpactedSymbol` with peer claimed paths, and emits only a non-blocking advisory notice (`permission_decision: None`)—or an explicit incomplete notice on stale/unavailable indexes or sub-budget timeouts.

We evaluated this prototype across **452 historical two-parent merges** (226 disjoint-file merges, 24 disjoint-file semantic breakages) from `bharathvbcr/GitPulse`, `bharathvbcr/DevCouncil`, and `bharathvbcr/Manvi` (`n = 5` repeated replay runs), plus **400 live `waylode-hook` invocations** (`n = 5` runs × 20 iterations per mode) measuring end-to-end hook latency and noise floor:

- **Latency passes:** Isolated `blast_advisory` overhead is **+1.0 to +3.2 ms** above steady-state hook latency (baseline noise floor `0.31 ms` p50 stdev, `0.64 ms` p95 stdev). Even including Waylode's per-user spawn-budget pacing shift on sustained bursts, raw p50 added latency is **128.98 ms** (`< 150 ms` target) and p95 added latency is **252.99 ms** (`< 300 ms` refutation threshold).
- **Recall on disjoint-file breakages outperforms all existing Waylode baselines:** Pooled recall is **0.3333** (GitPulse **0.6000**, DevCouncil **0.3750**, Manvi **0.1818**) compared to **0.0000** for same-file `PreToolUse`, `diff-tree --name-only`, and pairwise `git merge-tree`.
- **Precision triggers the `< 0.35` refutation criterion:** Pooled alert precision on disjoint merges is **0.1096** (GitPulse **0.0769**, DevCouncil **0.1579**, Manvi **0.1333**; pooled false-alarm rate **0.3218**). File-level 1-hop dependency edges (`at = Some(target)` without symbol/signature scoping) fire whenever a peer lane edits any caller of a hub file, even for non-breaking internal edits.

Accordingly, we record an explicit **`iterate`** decision: retain the flagged prototype as research infrastructure, do not ship it in default builds, and narrow the next iteration to **symbol-span + signature-delta filtering** before re-testing against the 0.55 precision bar.

---

## 2. Prototype Architecture and Safety Invariants

All hook extensions live in `src-tauri/src/hooks/blast_advisory.rs` and minimal `#[cfg(feature = "research-semantic-collision")]` hooks in `src-tauri/src/hooks/mod.rs` and `src-tauri/Cargo.toml`:

1. **Double gating:** Cargo feature `research-semantic-collision = []` (absent from `default = ["gui"]`, adding zero dependencies and preserving `--no-default-features` headless builds) AND runtime env `WAYLODE_RESEARCH_HOOK_BLAST=1`.
2. **Same-file isolation:** Executes only when `facts.ok && facts.others.is_empty()`. Existing same-file `Ask` / `shared_checkout_guard` behavior is untouched.
3. **Claim store contract:** Reads live `Declared` and `Observed` claims via `insights::claims::read_for_worktree` without widening `LOCK_WAIT_MS` (`20 ms`), without fsyncing `file-claims.jsonl`, and without modifying `FILE_CLAIM_SCHEMA_VERSION = 1`. Single-worktree edits with no peer claims short-circuit immediately to `Clean` without touching DevMap.
4. **Bounded 1-hop walk:** Invokes `codeintel::blast::blast_report(&root, None, Some(target), Some(1))` inside `within_budget(remaining.min(BLAST_SUB_BUDGET))` where `BLAST_SUB_BUDGET = 500 ms`.
5. **Non-blocking & loud-failure invariant:** Emits only `HookOutput` with `permission_decision: None` (`additional_context` + `system_message` on hits; `HookOutput::notice` with `INCOMPLETE` on stale/unavailable index, `complete: false`, or 500 ms sub-budget timeout). Never emits `PermissionDecision::Ask` or `PermissionDecision::Deny`.

---

## 3. Experimental Methodology

Reproducible harness: `scripts/research/replay_semantic_collision.py` (artifact saved at `docs/research/data/001-replay-results.json`).

### 3.1 Corpus and Ground Truth
We extracted recent first-parent two-parent merges (`max_merges = 180` per repo) with non-empty diffs on both parents relative to `git merge-base P1 P2`:
- **GitPulse:** 180 merges (78 disjoint-file = 43.3%, 36 textual conflicts, 18 post-merge fixups, 5 disjoint-file semantic breakages).
- **DevCouncil:** 124 merges (79 disjoint-file = 63.7%, 13 textual conflicts, 14 post-merge fixups, 8 disjoint-file semantic breakages).
- **Manvi:** 148 merges (69 disjoint-file = 46.6%, 47 textual conflicts, 2 evil merges, 21 post-merge fixups, 11 disjoint-file semantic breakages).

A merge is labeled a **semantic breakage** if either:
1. **Evil merge:** `git merge-tree --write-tree P1 P2` succeeds cleanly (`T_auto`), yet `git diff-tree -r --name-only T_auto M` is non-empty (manual integration edits required during merge); or
2. **Immediate post-merge fixup:** Within the next 3 first-parent commits after `M`, a commit whose subject indicates a build/type/regression fix or revert modifies at least one file in `F1 ∪ F2`.

### 3.2 Baselines Compared
1. **Same-file `PreToolUse`** (`src-tauri/src/hooks/mod.rs:L1223-L1278`): alerts iff `F1 ∩ F2 ≠ ∅`.
2. **`diff-tree --name-only` path intersection** (`src-tauri/src/insights/merge_conflicts.rs:L346-L414`): alerts iff `F1 ∩ F2 ≠ ∅`.
3. **Pairwise `git merge-tree`** (`src-tauri/src/insights/merge_conflicts.rs:L183-L212`): alerts iff `git merge-tree --write-tree P1 P2` exits non-zero.
4. **Owhadi-Kareshk et al. lightweight Git features** (`DOI:10.1109/ESEM.2019.8870173`): branch commit counts, changed file counts, total line churn (`git diff --numstat`), and shared parent-directory overlap (`same_dir_overlap && (total_churn >= 150 || total_files >= 8)`).
5. **1-hop Blast-Cone Advisory** (this prototype): alerts iff any file edited on one lane lies in the 1-hop static inbound dependency cone of a file claimed by the peer lane.

---

## 4. Empirical Results

### 4.1 Accuracy on Disjoint-File Merges (Primary Target, `n = 5` Replay Runs)

| Repository | Predictor | TP | FP | TN | FN | Precision | Recall | False-Alarm Rate | F1 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **GitPulse** (78 disjoint, 5 breakages) | Same-file `PreToolUse` | 0 | 0 | 73 | 5 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | `diff-tree --name-only` | 0 | 0 | 73 | 5 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | Pairwise `git merge-tree` | 0 | 0 | 73 | 5 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | Owhadi-Kareshk Git features | 4 | 33 | 40 | 1 | 0.1081 | 0.8000 | 0.4521 | 0.1905 |
| | **1-hop Blast-Cone Advisory** | **3** | **36** | **37** | **2** | **0.0769** | **0.6000** | **0.4932** | **0.1364** |
| **DevCouncil** (79 disjoint, 8 breakages) | Same-file `PreToolUse` | 0 | 0 | 71 | 8 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | `diff-tree --name-only` | 0 | 0 | 71 | 8 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | Pairwise `git merge-tree` | 0 | 0 | 71 | 8 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | Owhadi-Kareshk Git features | 4 | 37 | 34 | 4 | 0.0976 | 0.5000 | 0.5211 | 0.1633 |
| | **1-hop Blast-Cone Advisory** | **3** | **16** | **55** | **5** | **0.1579** | **0.3750** | **0.2254** | **0.2222** |
| **Manvi** (69 disjoint, 11 breakages) | Same-file `PreToolUse` | 0 | 0 | 58 | 11 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | `diff-tree --name-only` | 0 | 0 | 58 | 11 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | Pairwise `git merge-tree` | 0 | 0 | 58 | 11 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | Owhadi-Kareshk Git features | 5 | 32 | 26 | 6 | 0.1351 | 0.4545 | 0.5517 | 0.2083 |
| | **1-hop Blast-Cone Advisory** | **2** | **13** | **45** | **9** | **0.1333** | **0.1818** | **0.2241** | **0.1538** |
| **Pooled** (226 disjoint, 24 breakages) | Same-file / `diff-tree` / `merge-tree` | 0 | 0 | 202 | 24 | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| | Owhadi-Kareshk Git features | 13 | 102 | 100 | 11 | 0.1130 | 0.5417 | 0.5050 | 0.1871 |
| | **1-hop Blast-Cone Advisory** | **8** | **65** | **137** | **16** | **0.1096** | **0.3333** | **0.3218** | **0.1649** |

Replay scoring stability across `n = 5` repeated runs: GitPulse `13.24 ± 0.25 ms`, DevCouncil `12.91 ± 7.29 ms`, Manvi `6.21 ± 0.29 ms` (zero accuracy variance across runs; deterministic replay).

### 4.2 Accuracy on All Two-Parent Merges (`any_conflict = textual || evil || post_merge_fixup`)

| Repository | Predictor | Precision | Recall | False-Alarm Rate | F1 |
|---|---|---:|---:|---:|---:|
| **GitPulse** (180 merges) | Same-file `PreToolUse` / `diff-tree` | 0.3824 | 0.8864 | 0.4632 | 0.5342 |
| | Pairwise `git merge-tree` | 1.0000 | 0.8182 | 0.0000 | 0.9000 |
| | Owhadi-Kareshk Git features | 0.3094 | 0.9773 | 0.7059 | 0.4699 |
| | 1-hop Blast-Cone Advisory (standalone) | 0.3009 | 0.7727 | 0.5809 | 0.4331 |
| **DevCouncil** (124 merges) | Same-file `PreToolUse` / `diff-tree` | 0.3778 | 0.6800 | 0.2828 | 0.4857 |
| | Pairwise `git merge-tree` | 1.0000 | 0.5200 | 0.0000 | 0.6842 |
| | Owhadi-Kareshk Git features | 0.2442 | 0.8400 | 0.6566 | 0.3784 |
| | 1-hop Blast-Cone Advisory (standalone) | 0.3333 | 0.7200 | 0.3636 | 0.4557 |
| **Manvi** (148 merges) | Same-file `PreToolUse` / `diff-tree` | 0.6962 | 0.8333 | 0.2927 | 0.7586 |
| | Pairwise `git merge-tree` | 1.0000 | 0.7121 | 0.0000 | 0.8319 |
| | Owhadi-Kareshk Git features | 0.5273 | 0.8788 | 0.6341 | 0.6591 |
| | 1-hop Blast-Cone Advisory (standalone) | 0.6667 | 0.5758 | 0.2317 | 0.6179 |

### 4.3 Live `waylode-hook` Latency and Noise Floor (`n = 5` Runs × 20 Invocations)

Measured end-to-end process wall-clock latency of `waylode-hook collision-guard` (debug headless binaries, isolated fresh git repository per mode):

| Mode | p50 (ms) | p95 (ms) | Mean (ms) | Inter-run p50 stdev (ms) | Inter-run p95 stdev (ms) | Stdout behavior |
|---|---:|---:|---:|---:|---:|---|
| `default_build` (feature off) | 90.75 | 92.80 | 91.03 | **0.31** (noise floor) | **0.64** (noise floor) | Silent (`""`) |
| `flagged_env_off` (`BLAST=0`, runs 1–2 pre-throttle / runs 4–5 steady) | 89.94 / 216.42 | 92.10 / 343.47 | 169.57 | 63.24 (transition) | 137.42 (transition) | Silent (`""`) |
| `flagged_on_no_peer_claims` (`BLAST=1`, empty peer claims) | 217.54 | 344.23 | 250.14 | 0.47 | 2.09 | Silent (`""`) |
| `flagged_on_with_peer_claim` (`BLAST=1`, live peer claim) | 219.73 | 345.79 | 249.72 | 0.72 | 0.95 | Non-blocking `INCOMPLETE` JSON notice |

**Key latency observation:** During sustained rapid spawning (> ~150 hook invocations within the sliding window), Waylode's existing per-user `run_process_with_shared_spawn_budget()` paces hook spawns by ~125 ms regardless of whether `WAYLODE_RESEARCH_HOOK_BLAST` is `0` or `1` (`flagged_env_off` runs 4–5 = `216.42 ms` vs `flagged_on_no_peer_claims` = `217.54 ms` vs `flagged_on_with_peer_claim` = `219.73 ms`). Thus:
- **True isolated `blast_advisory` overhead:** **+1.1 ms** on no-peer-claim short-circuit; **+3.3 ms** when reading `file-claims.jsonl` and querying DevMap (cold/missing map).
- **Conservative upper bound (including spawn-budget shift):** **+128.98 ms** p50 (`< 150 ms` hypothesis target) and **+252.99 ms** p95 (`< 300 ms` refutation ceiling).

---

## 5. Literature Context

- **Post-hoc LLM repair is insufficient:** Merge-Bench ([arXiv:2605.25890](https://arxiv.org/pdf/2605.25890)) demonstrates that frontier LLMs resolve fewer than 60% of real merge conflicts after the fact, motivating pre-edit prediction before divergent work accumulates.
- **Agentic conflict severity scales with churn:** AgenticFlict ([arXiv:2604.03551](https://arxiv.org/html/2604.03551v1)) shows AI agent conflict rates and severity grow with PR churn—consistent with our Owhadi-Kareshk churn baseline capturing 54.2% of disjoint breakages.
- **Static dependency impact vs. file-level granularity:** DeltaImpactFinder ([arXiv:1509.04207](https://arxiv.org/abs/1509.04207), `DOI:10.1145/2811237.2811299`) and BUCOND literature reviews (`arXiv:2310.04269`, `arXiv:2507.19432`) show that static dependency impact analysis catches cross-file semantic conflicts that textual merge tools miss, **provided** impact is scoped to changed symbols/API surfaces rather than whole files. Our empirical 0.1096 file-level precision directly confirms why whole-file 1-hop cones are too noisy.
- **Lightweight Git priors:** Owhadi-Kareshk et al. (`DOI:10.1109/ESEM.2019.8870173`) demonstrate that cheap Git metadata (commit counts, file counts, churn, module overlap) provides strong recall signals (0.5417 pooled here) at near-zero compute cost, though with high false-alarm rate (0.5050 vs. 0.3218 for 1-hop blast).

---

## 6. Decision and Next-Iteration Specification

### Decision: `ITERATE`

| Criterion | Target / Refutation Floor | Measured Result | Verdict |
|---|---|---|---|
| Median added hook latency | `< 150 ms` | `+1.1 to +3.3 ms` isolated (`+128.98 ms` worst-case w/ spawn-budget pacing) | **Pass** |
| p95 added hook latency | `<= 300 ms` above noise floor | `+2.3 ms` isolated (`+252.99 ms` worst-case) | **Pass** |
| Recall on disjoint-file breakages | `>= 0.45` target / `>= 0.25` floor | `0.3333` pooled (`0.6000` GitPulse, `0.3750` DevCouncil, `0.1818` Manvi) | **Partial (clears floor)** |
| Alert precision on disjoint merges | `>= 0.55` target / `>= 0.35` floor | `0.1096` pooled (`0.0769`–`0.1579`) | **Refuted (`< 0.35`)** |

Because alert precision (`0.1096`) falls below the `0.35` refutation criterion, **this prototype must NOT be enabled by default**. However, because hook latency is negligible and 1-hop blast cones cut false-alarm rate by 36% relative to Git churn heuristics (`0.3218` vs `0.5050`) while catching disjoint breakages completely missed by same-file `PreToolUse` and `git merge-tree`, dropping the direction entirely would leave a validated latency budget unused.

### Concrete Iteration / Adoption Handoff Spec (for Research 002)
Before proposing promotion out of `research-semantic-collision`, implement and re-benchmark the following three precision filters on the same 3-repo replay harness:
1. **Symbol-span seeding (`at = path:start-end`):** Pass the exact edited line range from `HookInput.incoming` (`Edit`/`MultiEdit`) into `codeintel::blast::blast_report` rather than whole-file `at = path`, eliminating false alarms from edits to private helpers inside hub modules.
2. **Public signature / export delta filter:** Fire the advisory only when `HookInput.incoming` touches a public signature, struct/type definition, trait/interface, or exported symbol (following DeltaImpactFinder, `DOI:10.1145/2811237.2811299`).
3. **Hybrid gating with Owhadi-Kareshk churn prior:** Require both a 1-hop symbol-level blast intersection AND active peer churn/freshness (`age < 5 min` or peer diff touches the imported symbol), targeting `precision >= 0.55` and `recall >= 0.45` on disjoint-file breakages while keeping `p95` added latency `< 100 ms`.
