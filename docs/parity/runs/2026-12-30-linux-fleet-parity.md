# Run of 2026-12-30: Linux x86_64 Fleet Coordination & Production-Fidelity Parity

[Runs index](README.md) · [Matrix](../MATRIX.md) · [Gaps and owners](../GAPS.md)

Structured results: [`2026-12-30-linux-fleet-parity.json`](2026-12-30-linux-fleet-parity.json)

First multi-tool plain-Git fleet coordination parity run on Linux x86_64 covering **10, 50, and 100 concurrent branches** (80% clean / 20% deterministic hot-file conflict cohort) across:

- **Waylode (unthrottled)** — `fleet_coordination` micro-benchmark (`run_process_with_unlimited_spawn_rate()`, `verify_in_scratch = false`)
- **Waylode (production)** — `fleet_coordination_production` with the real production `SpawnGate` (`SPAWN_BURST = 192`, `SPAWN_PER_SEC = 8`) and `verify_in_scratch = true` executing a deterministic local `make verify` hook in each scratch worktree
- **Plain Git** — sequential `git merge --no-ff --no-edit` baseline
- **`git-town` v24.3.0**, **`wt` (worktrunk) v0.86.0**, and **`gtr` (git-worktree-runner) v3.3.1** — pinned local plain-Git OSS binaries verified by SHA-256 (`fallback = false`, zero paid accounts, `jj` excluded)

## Key findings

1. **Unthrottled Waylode outperforms all three plain-Git OSS orchestrators on wall time and CPU at every scale** (100 branches p50: Waylode `9.53 s` vs `git-town` `12.94 s`, `wt` `18.85 s`, `gtr` `44.23 s`) while also catching `2 / 90 / 128` pre-landing collisions and attributing `10 / 50 / 100` commits.
2. **Production `SpawnGate` throttling dominates wall time at scale.** With the real `SpawnGate` (`SPAWN_BURST = 192`, `SPAWN_PER_SEC = 8`) and `verify_in_scratch = true` active, Waylode's wall-clock p50 rises from `0.95 s -> 18.07 s` (10 branches), `4.18 s -> 67.20 s` (50 branches), and `9.53 s -> 128.01 s` (100 branches), even though CPU time remains low (`1.42 s`, `5.32 s`, `10.67 s`). Roughly 91% of production wall time is spent waiting on the 8 spawns/sec subprocess rate limit rather than CPU or disk I/O.
3. **Every arm reports full resource and noise-floor telemetry** (`noise_floor_ns`, `cpu_ms`, `rss_kib`, `disk_bytes`) and lands the exact `8 / 40 / 80` clean branches while rejecting `2 / 10 / 20` conflicting branches.

## 10 branches (8 clean / 2 conflicting)

| Arm | n | min | p50 | p95 | Landed | Conflicts | Pre-land collisions | CPU (ms) | RSS (KiB) | Disk (bytes) | Noise floor (ns) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Waylode (unthrottled) | 3 | 896.6 ms | 946.2 ms | 990.6 ms | 8 | 2 | 2 | 989.8 | 92,316 | 685,391 | 81,653 |
| Waylode (production) | 2 | 18.00 s | 18.07 s | 18.07 s | 8 | 2 | 2 | 1,425.0 | 98,248 | 85,255 | 111,445 |
| Plain Git | 3 | 106.1 ms | 106.5 ms | 110.1 ms | 8 | 2 | 0 | 107.9 | 90,500 | 67,265 | 81,653 |
| git-town v24.3.0 | 3 | 1.18 s | 1.20 s | 1.20 s | 8 | 2 | 0 | 1,358.5 | 90,500 | 145,204 | 81,653 |
| wt v0.86.0 | 3 | 1.58 s | 1.64 s | 1.69 s | 8 | 2 | 0 | 1,836.2 | 660,492 | 168,596 | 39,626 |
| gtr v3.3.1 | 3 | 4.76 s | 4.81 s | 5.78 s | 8 | 2 | 0 | 4,985.6 | 90,456 | 130,564 | 32,300 |

## 50 branches (40 clean / 10 conflicting)

| Arm | n | min | p50 | p95 | Landed | Conflicts | Pre-land collisions | CPU (ms) | RSS (KiB) | Disk (bytes) | Noise floor (ns) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Waylode (unthrottled) | 3 | 4.03 s | 4.18 s | 4.42 s | 40 | 10 | 90 | 4,461.9 | 91,052 | 2,288,937 | 74,983 |
| Waylode (production) | 2 | 62.00 s | 67.20 s | 67.20 s | 40 | 10 | 90 | 5,315.6 | 88,736 | 345,473 | 120,282 |
| Plain Git | 3 | 549.7 ms | 564.6 ms | 571.6 ms | 40 | 10 | 0 | 566.3 | 91,052 | 212,613 | 74,983 |
| git-town v24.3.0 | 3 | 6.04 s | 6.07 s | 6.22 s | 40 | 10 | 0 | 6,938.1 | 91,052 | 498,249 | 74,983 |
| wt v0.86.0 | 3 | 8.61 s | 8.69 s | 10.45 s | 40 | 10 | 0 | 9,553.2 | 661,016 | 755,327 | 94,504 |
| gtr v3.3.1 | 3 | 22.13 s | 22.23 s | 22.27 s | 40 | 10 | 0 | 23,199.4 | 90,776 | 491,747 | 307,809 |

## 100 branches (80 clean / 20 conflicting)

| Arm | n | min | p50 | p95 | Landed | Conflicts | Pre-land collisions | CPU (ms) | RSS (KiB) | Disk (bytes) | Noise floor (ns) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Waylode (unthrottled) | 3 | 8.98 s | 9.53 s | 10.13 s | 80 | 20 | 128 | 10,222.8 | 92,064 | 4,533,297 | 33,491 |
| Waylode (production) | 2 | 116.03 s | 128.01 s | 128.01 s | 80 | 20 | 128 | 10,668.9 | 90,580 | 719,619 | 62,355 |
| Plain Git | 3 | 1.19 s | 1.20 s | 1.20 s | 80 | 20 | 0 | 1,194.6 | 92,064 | 391,719 | 33,491 |
| git-town v24.3.0 | 3 | 12.87 s | 12.94 s | 13.05 s | 80 | 20 | 0 | 14,598.8 | 92,032 | 1,041,278 | 33,491 |
| wt v0.86.0 | 3 | 18.80 s | 18.85 s | 18.91 s | 80 | 20 | 0 | 20,627.5 | 661,948 | 1,768,134 | 115,122 |
| gtr v3.3.1 | 3 | 43.90 s | 44.23 s | 44.70 s | 80 | 20 | 0 | 46,080.3 | 91,008 | 1,043,174 | 138,307 |

## OSS CLI parity baseline (`scripts/bench-competitor-parity.mjs --smoke`)

| Row | n | min | p50 | p95 | spread (p95 - min) | Noise floor (ns) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `git log --topo-order -n 2000` | 3 | 170.1 ms | 187.1 ms | 197.5 ms | 27.4 ms | 122,263 |
| `git status --porcelain=v2` | 3 | 41.8 ms | 42.4 ms | 60.4 ms | 18.6 ms | 122,263 |
| `noise_floor null A` | 3 | 5.1 ms | 5.5 ms | 5.8 ms | 0.7 ms | 122,263 |
| `noise_floor null B` | 3 | 5.0 ms | 5.5 ms | 5.7 ms | 0.8 ms | 122,263 |

## Environment and pinned tool digests

- **Host**: Linux `x86_64`, 4 CPUs, commit `8c00a17e532c`
- **Mode**: `--smoke` (interleaved rounds; `n = 3` for `fleet_coordination`, `n = 2` for `fleet_coordination_production`)
- **Production fidelity settings**: `SpawnGate` active (`SPAWN_BURST = 192`, `SPAWN_PER_SEC = 8`), `verify_in_scratch = true` (`.waylode/ci.toml` -> `make verify`)

| Tool | Version | SHA-256 (Linux x86_64 archive) | Fallback |
| --- | --- | --- | --- |
| `git-town` | `24.3.0` | `541e1a8d3147c53fcc231244afa5aa5fafc0e0f00003a6a218555be8384bb90d` | `false` |
| `wt` (worktrunk) | `0.86.0` | `e04548e77d62be50afccf9117acbac1daf51f0f882e1b2718b5bf9def84488a2` | `false` |
| `gtr` (git-worktree-runner) | `3.3.1` | `bbf47f4de0f1cba79b4b3d94fe07b93e319c35c26e1f1968c016682deb086f2f` | `false` |
