# Head-to-head runs

[About this matrix](../README.md) · [Matrix](../MATRIX.md) · [Gaps and owners](../GAPS.md)

Results of [`scripts/bench-head-to-head.mjs`](../../../scripts/bench-head-to-head.mjs), one JSON file per run. This page was written on 2026-12-25, before the first timed run, so the numbers could not shape the rules.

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

"Graph first paint" is filled only if screenshots show the commit graph on screen at the moment that was timed. An app without a graph on its first screen stays **?**.
