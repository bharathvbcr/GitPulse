# Competitor parity

[Documentation index](../README.md) · [Matrix](MATRIX.md) · [Gaps and owners](GAPS.md) · [Advantages](ADVANTAGES.md) · [What changed](CHANGES.md) · [Why Waylode](../WHY_WAYLODE.md)

This folder records where Waylode stands against the tools a developer would otherwise use: six Git clients, eight agent workbenches and two code editors. Its job is to be accurate, including where Waylode is behind. [Why Waylode](../WHY_WAYLODE.md) makes the case for the product; this makes no case.

## What a cell means

| Symbol | Status | Needs |
| :---: | --- | --- |
| ✅ | `yes` | A source that says so, and that meets the criterion's `test` in [criteria.json](criteria.json) |
| ◐ | `partial` | The same, with the limit named in the evidence |
| ❌ | `no` | A source that says it is missing (`stated`), or a fact that rules it out (`structural`) |
| n/a | `na` | A source showing the criterion cannot apply |
| **?** | `unverified` | Nothing: it was not found in the pages read, or was not measured |

A **†** marks a Waylode cell that rests on work on `main` that is in no published release. Every other product is judged on what it ships. Remove the mark (`unreleased` in `data/waylode.json`) when a release with the feature is published.

Not finding a feature is never a ❌. Every source carries the date it was read. Competitor cells cite the vendor's own public pages. Waylode's cells cite code or tests in this repository, because our own docs are a claim like any other.

A performance cell stays **?** until a reproduced head-to-head run is committed, whatever a vendor says about its speed, and whatever we say about ours. [Head-to-head runs](runs/README.md) says how a result becomes a cell.

Waylode's cells come from reading the source and tracing each feature to something a user can reach. The app was not run for them, so a cell says a feature is built and wired, not that it was watched working.

## How close calls were settled

- A cap on subagents in one session counts as a fixed limit on agents, so `partial`. A cap on something else (terminals, workflow runs) does not count.
- A changelog line that fixes a screen reader bug but names no reader is `unverified`.
- A vendor's preview feature counts, with the preview named in the evidence, except on the platform rows, where a beta is `partial`.
- Recovery through the reflog without an undo command is `partial`, for Waylode as for the others.
- Agents on a machine the user supplies are `partial` for "run with the computer off".
- An app that relays another vendor's permission requests with its own allow and deny buttons is `partial` for "command and policy guard". Rules have to be enforced by the app, or by the agent its vendor ships.
- A list that covers only some agents, such as the vendor's own or those in the open repository, is still `yes` for "finds agents it did not start", with the limit named. Waylode's list is limited too.
- A feature found on one of a product's platforms counts, with the platform named.

## Files

| File | Edit by hand? |
| --- | --- |
| `criteria.json` | Yes. The capabilities, and the test each one applies to every product |
| `owners.json` | Yes. Maps every area ID in `criteria.json` to its owning loop name, loop ID, and handoff status |
| `data/<product>.json` | Yes. One product's cells and sources |
| `MATRIX.md`, and the three tables in [Why Waylode](../WHY_WAYLODE.md) | No. Run `node scripts/parity-matrix.mjs`. `summaries` in `criteria.json` picks the rows of the shorter tables; a row where Waylode is behind is added whether it is picked or not |
| `runs/` | The `.md` pages. The `.json` results are written by the harness |
| `GAPS.md` | Yes. What Waylode lacks, the loop that owns it, and what done means |
| `CHANGES.md` | Yes. What each re-check changed |
| `ADVANTAGES.md` | Yes. What Waylode does that others do not, and the test that guards each promise |

`scripts/parity-matrix.test.ts` and `scripts/parity-gaps.test.ts` run in the normal test suite. They fail on a claim with no source, a "no" that only means "not found", a performance cell without a run, an `owners.json` area mismatch, a missing cited file path in `GAPS.md`, or a table that does not match the data. Neither test reads the clock or the network, so an old source never fails a pull request.

## Monthly re-check

A scheduled GitHub Actions workflow (`.github/workflows/parity-recheck.yml`) runs on the 1st of every month (and on manual `workflow_dispatch`) with read-only permissions. It runs `--check`, `--stale 31`, `--verify-quotes`, and `--coverage`, and writes a job summary without auto-committing any claims.

To run the same audit locally:

1. List the sources that are due:

   ```sh
   node scripts/parity-matrix.mjs --stale 31
   ```

2. Fetch each cited page (one request at a time per host) and look for the quote a cell rests on. A quote that is gone means the cell has to be read again:

   ```sh
   node scripts/parity-matrix.mjs --verify-quotes
   ```

3. Print total, per-area, and per-product-group verified/unverified coverage counts:

   ```sh
   node scripts/parity-matrix.mjs --coverage
   ```

4. Read each vendor's changelog since the last check, and change the cells it affects. Move a source's `checked` date only after opening it.
5. Regenerate the matrix, add a dated entry to [CHANGES.md](CHANGES.md) saying what changed (or that nothing did), and move any new gap into [GAPS.md](GAPS.md).

## Rules

- Read public pages only, one at a time, within each site's terms. Do not sign in, get around a block or crawl.
- Describe what a product does in our own words. Do not copy its interface, assets or branding into Waylode.
- Product names belong to their owners and are used here only to identify them.
