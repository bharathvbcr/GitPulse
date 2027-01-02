# What changed

[About this matrix](README.md) · [Matrix](MATRIX.md) · [Gaps and owners](GAPS.md)

Newest first. Each re-check adds an entry, including one that changed nothing.

## 2026-12-29: PR workflow head-to-head baseline added

- Added two performance criteria (`perf.pr_steps` and `perf.pr_open_to_merge`) backed by the automated Playwright PR workflow benchmark (`scripts/bench-pr-workflow.mjs`) and its initial five-round interleaved [baseline run](runs/2026-12-29-linux-pr-workflow.md) against a local recorded-fixture GitHub web UI replay server.
- Waylode scores ✅† on PR workflow steps (157 discrete steps with 0 page reloads vs 158 with 10 page reloads) and ◐† on PR open-to-merge time (median 4.98 s vs 1.38 s on loopback replay). All other products remain unverified until measured.

## 2026-12-29: automated parity verification, owners manifest, and main reconciliation

- Added `docs/parity/owners.json` mapping all 11 areas in `criteria.json` to their owning loop name, loop ID, and handoff status, validated offline during `node scripts/parity-matrix.mjs --check`.
- Extended `scripts/parity-matrix.mjs` with `--coverage` to report total, per-area, and per-group verified/unverified cell counts.
- Added `.github/workflows/parity-recheck.yml` (monthly cron plus manual `workflow_dispatch`, read-only) to run `--check`, `--stale 31`, `--verify-quotes`, and `--coverage` and publish a job summary without auto-committing claims.
- Reconciled all six active owning loops in `GAPS.md` and `ADVANTAGES.md` (`KUIsJS5UEhs`, `v9A48K718a4`, `gXtBhZ3eJl8`, `YgeXk1glU_s`, `AbpLxb-GwR4`) and closed P5 (#2417), S1 (multi-vendor Mavi chat in `MaviNewThread.svelte` and `providers.ts`), A1 (`sysload::admit` for local Mavi threads in `e7a35cf19`), and G2 (paginated, rename-following, space-safe file history), updating matching cells in `data/waylode.json` (`agents.load` moves from ◐ to ✅†).
- Verified four previously unverified cells from public vendor sources: GitHub Desktop `pr.hosts` (❌), lazygit `pr.review` (❌), Claude Code Desktop `agents.multi_vendor` (❌), and Codex app `agents.multi_vendor` (❌). Of 1,139 total cells, 694 are now verified (60.9%) and 445 are unverified.

## 2026-12-27: import reads GitHub Desktop and Sublime Merge only when picked

- Waylode's import reads these two only after the person picks them, as it does Tower, Fork, Conductor and T3 Code. Opening the window reads five tools. "Import from other tools" stays ✅ †.

## 2026-12-27: settings sync through a folder

- Waylode's "Settings sync" stays ◐ with a new note. Settings now follow a file in a folder the user picks, and the user still brings the sync app or repository that moves it.
- P4 is closed: it is built and its done test is met. The cell stays ◐ on purpose, as the gap says.

## 2026-12-26: import reads Sublime Merge

- Waylode's import also lists Sublime Merge's recent and open repositories. "Import from other tools" stays ✅ †; its note names the seventh source.
- P2 stays open for Tower, Fork, Conductor, T3 Code and Orca.

## 2026-12-26: import reads GitHub Desktop

- Waylode's import also lists GitHub Desktop's repositories. "Import from other tools" stays ✅ †; its note names the sixth source.
- P2 stays open for Tower, Fork, Sublime Merge, Conductor, T3 Code and Orca.

## 2026-12-25: import opens several repositories

- Waylode's "Import from other tools" goes from ◐ to ✅, with a † until it is in a release. It opens the chosen repositories together and keeps their groups as workspaces. The other products were rated ✅ for importing one kind of thing, so the same test applies.
- P2 stays open for the tools Waylode does not read.

## 2026-12-25: first performance results

- The first [head-to-head run](runs/2026-12-25-linux.md) fills 15 cells: five measures for Waylode, Sublime Merge and lazygit. Of 1,139 cells, 690 now have a source and 449 are unverified.
- Waylode is ◐ on all five. Sublime Merge is ✅ for scrolling and status refresh, lazygit for scrolling and memory.
- lazygit's status refresh was measured again on one repository, because the first run always changed the file at the same point of its 10-second cycle.
- "Time to merged result" stays unverified: it needs signed-in agents.
- Why Waylode now gives the numbers instead of saying nothing was measured.

## 2026-12-25: three cells corrected after review

- Fork's stacked branches, GitKraken's pull request review and the Codex app without an account go from ◐ to ✅. Each cell had asked for more than its test does.
- A Waylode feature that is only on `main` now ranks below a competitor's shipped part of it. That adds two rows to the Why Waylode tables where Waylode is behind: submodules and Git LFS, and reviewing the agent's changes.

## 2026-12-25: four rows added

- Several repositories in one window, agents filing follow-up tasks, finding agents the app did not start, and a command and policy guard: 68 cells, of which 46 have a source and 22 are unverified. The matrix is now 67 criteria and 1,139 cells: 675 with a source, 464 unverified. This closes P6.
- Waylode is ◐ for the guard. The old table said the same, but not how narrow it is: without a task scope, a command outside the allowlist runs without a notice. Why Waylode now says so.
- Compared with the old tables, the guard moves from ◐ to ✅ for Cursor and the Codex app, whose hooks or rules can refuse a command, and from ✅ to ◐ for Zed, whose rules cover its built-in agent only.
- Three rules for close calls were added to [About this matrix](README.md).

## 2026-12-25: VS Code and Zed added

- Both are in a new "Code editors" group, read and then refuted by the same rules as the others. The matrix is now 16 products and Waylode: 1071 cells, of which 629 have a source and 442 are unverified. All 572 competitor cells that make a claim carry a quote that was found on the cited page.
- Zed's settings sync is unverified rather than ❌: its roadmap lists the request as in progress, and no page says that sync is missing.
- VS Code's telemetry is ◐: the documentation says one setting turns all of it off, and the licence says some collection cannot be opted out of.
- Why Waylode said Zed's Git Graph came with 1.28.1. The release notes of 1.24.2 already mention it, so the version was removed.
- No cell of another product changed.

## 2026-12-25: first version

- 14 products and Waylode against 63 criteria: 945 cells, of which 536 have a source and 409 are unverified. 90 of the unverified cells are performance, where nothing has been measured yet.
- One reader filled each product's file from the vendor's pages, and a second tried to refute it. All 479 competitor cells that make a claim carry a quote that was found on the cited page that day.
- Waylode's cells were read from the source at `f6c00e7f`. 15 of them rest on work that is in no published release and carry a †.
- Vendor news that affects the table: Cursor's documentation now redirects to Grok Build Desktop, and Vibe Kanban is maintained by its community since the company behind it closed.

The comparison tables in [Why Waylode](../WHY_WAYLODE.md) are now drawn from this matrix instead of being kept by hand. VS Code, Zed and five rows that had no quoted source were not carried over. All but the app runtime were added later that day.

The same day, the sentences in our own documentation that the matrix had shown to be wrong were corrected. No cell changed.
