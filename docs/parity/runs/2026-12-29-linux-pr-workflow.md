# Run of 2026-12-29: Linux, PR workflow head-to-head

[How a run becomes a cell](README.md) · [Matrix](../MATRIX.md) · [Gaps and owners](../GAPS.md)

Results: [`2026-12-29-linux-pr-workflow.json`](2026-12-29-linux-pr-workflow.json)

Measured across **5 interleaved rounds** (rotating the starting arm each round) against the fixed recorded pull request fixture (`acme/gitpulse#42`).

## End-to-end summary (open PR → reviewed & merged)

| Metric | Waylode (median, range) | GitHub web UI (median, range) |
| --- | --- | --- |
| Total discrete steps | 157 (157–157, spread 0) | 158 (158–158, spread 0) |
| Open-to-merge duration | 4.98 s (4.60 s–5.78 s, spread 1.19 s) | 1.38 s (1.29 s–1.50 s, spread 203 ms) |
| Step breakdown (clicks / keystrokes / tab switches / page reloads) | 24 / 129 / 4 / 0 | 19 / 129 / 0 / 10 |

## Stage-by-stage breakdown

| Stage | Waylode steps | GitHub web UI steps | Waylode median (min–max, spread) | GitHub web UI median (min–max, spread) |
| --- | ---: | ---: | --- | --- |
| Open pull request | 74 | 74 | 855 ms (838 ms–1.15 s, spread 310 ms) | 191 ms (187 ms–205 ms, spread 18 ms) |
| Inspect diff & submit review | 35 | 35 | 921 ms (861 ms–1.13 s, spread 266 ms) | 345 ms (334 ms–365 ms, spread 31 ms) |
| Post & resolve inline comment | 41 | 39 | 1.68 s (1.54 s–1.91 s, spread 374 ms) | 376 ms (347 ms–450 ms, spread 103 ms) |
| Triage failing CI check | 5 | 5 | 889 ms (788 ms–993 ms, spread 205 ms) | 219 ms (214 ms–237 ms, spread 23 ms) |
| Merge pull request | 2 | 5 | 740 ms (224 ms–808 ms, spread 584 ms) | 221 ms (201 ms–292 ms, spread 91 ms) |

## What was run

4 cores of Intel(R) Xeon(R) CPU @ 2.30GHz, 8 GB of memory, Linux 6.18.65 (x64), Playwright Chromium 1440x900, headless software drawing.

| Arm | Version |
| --- | --- |
| Waylode | main at 6efae792 (0.2.0-beta.2) |
| GitHub web UI | recorded-fixture replay (multi-page PR flow) |

- **Fixture:** `acme/gitpulse#42` (`feat/search` → `main`, head `cccccccccccc`, SHA-256 `058d1a4674937070…`).
- **Screenshot sanity checks:** Round 1 screenshots were captured for both Waylode (CI triage and merged state) and GitHub web UI (inline diff comment and merged state) and inspected to confirm zero error banners, empty views, or clipping.

## Read this before quoting a number

- **Local recorded-fixture replay server.** Both Waylode and GitHub web UI talked to the same loopback replay server on `127.0.0.1` so runs never mutate live GitHub repositories, consume external quotas, or include WAN latency. Real-world open-to-merge times on live `github.com` will be higher for both arms, and GitHub web UI's extra full-page navigations pay additional network round-trips on live connections.
- **Software rendering.** Headless Chromium ran in software drawing mode at `1440x900` with no hardware GPU.
- **Identical text inputs.** Both arms typed the exact same PR title, description, review summary, and inline comment (129 keystrokes total), so step differences reflect UI navigation, confirmation modals, tab switches, and page reloads rather than typing length.
- **Waylode safety confirmations.** Waylode intentionally prompts for confirmation before publishing external GitHub mutations (open PR, submit review, resolve thread, rerun CI, merge PR); every confirmation click is counted in Waylode's step total and duration.
- **Waylode on `main`.** Waylode was driven from its Svelte 5 PR components (`PullRequestCreate.svelte` and `PullRequestDetail.svelte`) via the Vite harness on `main`, not a published release binary.

## Products not run

| Product | Why |
| --- | --- |
| Graphite | Requires a paid account and external service; out of scope for the initial local-fixture baseline (runner `--config` supports adding arms once account/licence constraints are cleared) |
| Paid review tools | Out of scope for local-fixture runs to avoid paid API/account requirements |
