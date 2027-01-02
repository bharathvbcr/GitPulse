# Head-to-head runs

[About this matrix](../README.md) · [Matrix](../MATRIX.md) · [Gaps and owners](../GAPS.md)

Results of [`scripts/bench-head-to-head.mjs`](../../../scripts/bench-head-to-head.mjs), one JSON file per run. This page was written on 2026-12-25, before the first timed run, so the numbers could not shape the rules. What changed since is listed at the end.

| Run | Apps |
| --- | --- |
| [2026-12-25, Linux](2026-12-25-linux.md) | Waylode, Sublime Merge, lazygit |
| [2026-12-29, Linux (PR workflow)](2026-12-29-linux-pr-workflow.md) | Waylode, GitHub web UI (recorded-fixture replay) |

## How a run is done

- Same machine, same screen size, same repositories at fixed commits. Each start uses a fresh copy of a prepared profile.
- Every app is judged by what reaches the screen, never by what it reports about itself.
- Each round runs every app once, and the starting app moves on by one. At least five rounds, with nothing else running.
- Every app is looked at in a screenshot on every repository first. A run where an app shows an error, an empty window or another repository is thrown away.
- An app is left out when its licence forbids benchmarking, when it has no build for the machine, or when it needs an account. The run's notes name it and the reason.

## How a result becomes a cell

Each app's best (lowest) time or memory over the rounds is compared, repository by repository. For scrolling, each app's median rate is compared.

| Cell | Means |
| :---: | --- |
| ✅ | Within 10% of the best app in the run on all three repositories |
| ◐ | Measured, and more than 10% behind the best on at least one of them. The evidence gives the numbers |
| **?** | Not run, or the run did not measure this |

There is no ❌: a slower app still works. The same rule applies to Waylode. ✅ only says how an app did against the others in that run, not against apps that could not be run.

| Row | Taken from |
| --- | --- |
| Cold start | `ready_ms`: the whole window has reached the state it ends in |
| Graph first paint | `graph_ms`: the same, for the commit list alone. Filled only if the screenshots show a commit graph there |
| Scroll frame rate | `scroll_fps`, with each window's size, because a larger window draws more |
| Status refresh | `status_ms` |
| Memory | `memory_bytes`, every process of the app; for a terminal app, its terminal too |
| PR workflow steps | `total_steps`: discrete user steps (clicks, keystrokes, tab switches, page reloads) across all five PR stages in `scripts/bench-pr-workflow.mjs` |
| PR open-to-merge time | `total_ms`: median wall-clock duration from opening a pull request through diff review, inline comment resolution, failing CI triage and merge across at least five interleaved rounds |

An app without a graph on its first screen stays **?** for the graph row. A time that did not hold until the end of the watch is not used.

## Changes since the first run

- **2026-12-25:** each round now waits a different time before it changes the file. lazygit checks for changes every 10 seconds, and the first run always met it at the same point of that cycle. The quiet picture the change is compared with is taken after that wait. How a result becomes a cell did not change.
