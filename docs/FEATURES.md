# Waylode features

[Documentation index](README.md) · [Getting started](GETTING_STARTED.md) · [Onboarding & permissions](ONBOARDING.md) · [Installation](INSTALLATION.md) · [Why Waylode](WHY_WAYLODE.md) · [Agents guide](AGENTS_GUIDE.md) · [View reference](VIEW_REFERENCE.md)

This page lists what Waylode (also called "Whale") does, by area. Everything outside the [Coming](#coming) section is in the
code on `main` today, with one exception: the Land Queue's batch UI and MCP tool are coming in 0.2.0 (the engine,
desktop command and CLI are on `main`). Some features are on `main` but not in the current beta (`v0.2.0-beta.1`,
which still installs as `GitPulse.app` with `gitpulse-*` binaries); those are marked "on `main`, not in beta.1". For controls, prerequisites and limits of each view, see the
[view reference](VIEW_REFERENCE.md). Waylode is tested on macOS, and beta.1 is macOS only: CI is configured for
Windows and Linux, but nothing for them is published or tested, so some features below may behave differently or be missing there.

On `main` Waylode has 5 views (4 in beta.1, which has no Mavi) and 11 sections at HEAD: **Work** (Overview, Remote, Tasks), **Mavi** (on `main`, not in beta.1: a single pane of agent conversations and their changes), **Code** (Explorer, Map),
**History** (Graph, Diff) and **Insights** (Pulse, Coverage, Health, Storage). Fleet, the Agents plane and
the terminal dock sit beside them. The native layer exposes 465 commands to the frontend (at HEAD).

Contents: [1. One workspace](#1-one-workspace-for-every-project) · [2. Agent control plane](#2-agent-control-plane) ·
[3. Agent guards](#3-agent-guards-with-manvi) · [4. Code intelligence](#4-devcouncil-and-devmap-code-intelligence-whale-sonic) ·
[5. Task board](#5-task-board) · [6. Remote and GitHub](#6-remote-and-github) · [7. Git client](#7-git-client) ·
[8. Files and code](#8-files-and-code) · [9. Insights](#9-insights) · [10. Load scheduler](#10-load-scheduler) ·
[11. Terminal](#11-terminal) · [12. Customization](#12-customization) · [13. Platform](#13-platform) ·
[Coming](#coming)

## Signature Differentiators

Jump straight to the six capabilities that, combined, distinguish Waylode from the ADEs, editors, terminals, Git clients and agent tools checked on `2026-11-27` and `2026-11-28` (see [Why Waylode](WHY_WAYLODE.md)). The merge train's engine and CLI are on `main`; its batch UI and MCP tool are coming in 0.2.0:

| Differentiator | Core Shipped Mechanisms | Section |
| --- | --- | --- |
| **Code Index Integration (*Whale Sonic*)** | `StackedStore` (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy Tree-sitter `delta.sqlite`), layered blast radius that flags unattributed calls (`walk_incomplete`), regression suspects, `0.9`/`0.4` dead symbols, affected tests + scoped `CI:local` | [4. Code intelligence](#4-devcouncil-and-devmap-code-intelligence-whale-sonic) |
| **Cross-Vendor A2A & 3-Layer Radar (*Whale Song* / *Whale Pod*)** | Discovery of live sessions Waylode did not launch (Claude Code, Codex, Antigravity, DevCouncil, Manvi), peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_*`), structured asks for any MCP client (`waylode_inbox_*`), lane bus, **Send to agent** (live Claude Code or Antigravity session, or a Manvi managed run), 3-layer CSR/ODB collision radar (on demand) + a Claude Code `PreToolUse` edit hook (Claude Code only) | [2. Agent control plane](#2-agent-control-plane) |
| **Pure-ODB Merge Train & `git replay` Stacks** | AIMD batched Land Queue (`merge-tree --stdin`; lands several branches in one atomic update; CLI on `main`, batch UI and MCP tool coming in 0.2.0; the combined result is not re-tested), `git replay` stack restacking with disjoint-dirty fast path (on `main`, from the Work view's stack viewer); no shipped path creates a conflict proposal yet (the CLI lists and sweeps `refs/gitpulse/proposals/`) | [7. Git client](#7-git-client) |
| **Load & Agent Scheduler** | Agent launches refused (not queued) under memory pressure, swap, compressor or low disk by default, with a human-only **Admit anyway** (two minutes, after a system dialog); heavy cargo/go builds queue for build slots (sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix), one-click idle session parking (Claude Code and Antigravity sessions Waylode launched), pressure relief for running agents (on `main`, not in beta.1), macOS QoS isolation + shared git spawn gate, live host-load strip + APFS CoW caches | [10. Load scheduler](#10-load-scheduler) |
| **Verification-Gated Task Board** | Five-column cross-repo Kanban (up to 2,000 cards per fill), launch-from-card tracking, `waylode_add_task` dup-gated + `expected_revision`, `Done` gated on passed `HEAD` verification | [5. Task board](#5-task-board) |
| **Manvi Guards, Provenance & Native Git GUI** | command gate (eight statuses) (Claude Code only), `HostScope` fences, person-granted `.git` inode-bound trust, `dc-redact`, best-effort CAS pre-op undo (Claude Code's gated git commands and Waylode's own git operations; macOS), opt-in Turn Checkpoints (macOS; hand-enabled in `tools.json`; in-app list and diff on `main`, not in beta.1), WAL provenance, persistent `waylode-ptyd` + Browser pane (macOS), `~41 ms` lane solve of a synthetic linear 100k-row history | [3. Agent guards](#3-agent-guards-with-manvi) · [7. Git client](#7-git-client)

## 1. One workspace for every project

- **Repository tabs**, up to 1,000 open, with collapsible groups that survive a restart. At most 24
  repositories are watched at once (the rest are parked; the native layer allows 32 watch sessions, and the
  difference is room for evictions), and 24 recent
  repositories are remembered. Source: `MAX_OPEN_TABS`, `WATCH_POOL_SIZE` (24; the native `MAX_WATCHES` is 32) and `MAX_RECENT_REPOS` in the code.
- **Worktree tab stacks**: every checkout of a repository shares one tab, with a switcher.
- **Fleet** (`⌘⇧F`, the grid half of the Fleet and Agents tree, *Whale Pod*): a grid that compares repositories on churn, sync and health. Every cell is a value,
  *not scanned* or *could not read*; totals name what they could not count.
- **Work rows**: Work → Overview shows one row per place work is happening, blocked worktrees first.
- **Boards across repositories**: the global and saved-workspace task boards, from the **Tasks** button
  beside Fleet.
- **Repository logos** on tabs, with a picker, and a file explorer that can dock in the sidebar.

## 2. Agent control plane

- **Launchers**: six (Shell, Claude, Codex, Manvi, Grok, Antigravity) plus a Browser tab (macOS), from the dock.
  Default model and effort are set per launcher in **Settings → Agents**: Claude Code takes model, effort,
  fallback and advisor; Antigravity takes model and effort; Codex and Grok take model; Shell and Manvi take none.
- **Live session detection (session detection in *Whale Pod*)**, including sessions Waylode did not launch (Claude Code, Codex, Antigravity (CLI; the Antigravity IDE is detected on `main`, not in beta.1),
  DevCouncil and Manvi; not Grok). Where there is no process scan, unobservable kinds are disclosed via `UNOBSERVABLE_KINDS` rather than implied empty. The Windows
  code includes a process scan (untested; beta.1 publishes no Windows build). Sessions are available over MCP as `waylode_sessions`. The Agents plane (`⌘⇧A`) draws the checkouts,
  terminals and task attempts your repositories hold.
- **Agent tree**: parent and child sessions nested, collapsible and filterable.
- **Worktrees for agents (opt-in)**: an agent gets its own worktree when you choose one for a task attempt (or the checkout is busy), from the dock's "Isolated Worktree Agent Split…", or through Claude Code's own worktrees (`claude --worktree`) via Waylode's `WorktreeCreate` / `WorktreeRemove` hooks (beta.1 and `main`; Claude Code only). A plain dock launch runs in the current checkout. In those worktrees: APFS `clonefile` copy-on-write `node_modules`, `.turbo` and `target` caches (macOS; measured once on Waylode's own repo, 2026-11-14: one cloned `target` held 1.8 MB private bytes out of 66 GB logical vs 26.7 GB cold build), `.worktreeinclude`, and the
  DevMap `StackedStore` (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy Tree-sitter `delta.sqlite` overlays) for worktrees Waylode creates for agents, seeded from the main checkout (worktrees made in the Worktrees panel or by `waylode_worktree_create` get their own copy unless zero-copy is turned on) (`waylode_worktree_overlay_sync`; legacy `base_store_ref.json` / `overlay.json` formats are retired and refused). Reading the stacked store is in-process; building the index and the `delta.sqlite` overlays needs the separately installed `devmap` CLI.
- **Agent-to-agent communication (A2A peer bus, *Whale Song*)**: peer registry and mailbox for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_register`, `_peers`, `_send` with a 16 KiB bus cap (a session mailbox keeps up to 6 KiB inline, then a preview and a pointer to the bus copy) and hop limits, `_inbox`, `_wait` with file-watch waits (FSEvents on macOS) up to 45s). Messages arrive in the session without polling for Claude Code and Antigravity sessions Waylode launched (managed runs get them through Manvi); Codex and Cursor sessions get them at hook boundaries (`peer-inbox`, on `main`) and can poll with `waylode_agent_inbox` / `waylode_agent_wait`. Also structured asks for any MCP client (`waylode_inbox_post`, `_read`, `_withdraw`), worktree lane messages (`waylode_worktree_send_message`, `waylode_worktree_inbox`), and **Send to agent** to a live Claude Code or Antigravity session or a Manvi managed run (`0600` flock atomic mailbox + `waylode-hook deliver`).
- **Agent hand-off**: `waylode_kickoff_agent` posts a handoff thread for a `claude`, `agy` or `codex` lane, registers file claims before any edit and moves the card to In progress (skipped when there is no board). With its `spawn` argument it also starts the lane in a Waylode terminal; without `spawn` it starts no agent. `waylode_terminal_*` lets an agent run scoped child terminals and agents inside the app (macOS only).
- **3-layer collision radar, file claims and the collision guard hook**: Layer 1 declared/observed file and symbol claims (`waylode_worktree_claim` / `_release`), Layer 2 1-hop CSR call-graph semantic conflicts, and Layer 3 ODB `git merge-tree` check of committed work, which agents run on demand (`waylode_worktree_radar`; it does not warn automatically). The Claude Code `PreToolUse` collision hook asks before an edit to a file another worktree has uncommitted changes to, unless DevMap shows the edits touch different symbols or the index is stale (then it only informs). Its shared-checkout claim guard (Claude Code collision hook only; on `main`, not in beta.1): in a shared checkout, another live session's claim from the last 5 minutes asks by default; `enforce` denies even in `bypassPermissions` and `off` is advisory (`shared_checkout_guard`).
- **Follow agent**: a split pane that follows an agent's file edits live.
- **Turn checkpoints** (`refs/gitpulse/turns/`, macOS only; opt-in only by hand-editing `turn_checkpoints.enabled` in `tools.json`, with no setting in the app; Claude Code at turn start and end, Antigravity at turn end only; capture and the `waylode_turn_checkpoints` MCP tool, with omissions disclosure, are in beta.1 and `main`; the in-app list and diff are on `main`, not in beta.1; there is no restore button), the **ledger** and **provenance** (`waylode_ledger_events`, `waylode_provenance`, `waylode_landed`; provenance is read from transcripts for Claude Code and Codex, partly for Antigravity, and from the reflog only for other agents), and **merge prediction** (*Whale Song*): `waylode_merge_conflicts` runs `git merge-tree` for each pair of worktrees on different commits (up to 64; needs git 2.38+) in a quarantine, and `waylode_landed` reports whether and how a commit reached base (merge, fast-forward, squash, rebase or tree, meaning the content is already present).
- **Crash and reboot recovery** (on `main`, not in beta.1; *Whale Pod*): an app-wide notice lists the agent sessions a crash or reboot cut off, and "Reopen all" relaunches the Claude Code and Antigravity ones with resume, parents before children.
- **Review gate** (opt-in, off by default, per repository; in beta.1 and on `main`): when turned on for a repository, an agent attempt's commits cannot be merged or cherry-picked until a person records a review in the task's agent panel.
- **Notifications**, an attention inbox and a menu-bar status glyph.
- **Managed runs that survive quitting** (hosted `manvi serve`), on Unix.
- **Mavi threads** (on `main`, not in beta.1): structured Claude Code conversations only (local or on your own SSH hosts) with inline approvals, live per-turn changed files (`MaviFileDiff`), explicit `AskUserQuestion` choice cards (unanswered or declined questions are never treated as consent), child terminal tab cards, and cleanup via `cmd_mavi_close_thread_children` on forget. Mavi's new-thread form can hand off to an Antigravity terminal (local only).
- **MCP server for agents**: 86 tools (74 `waylode_*` — with legacy `gitpulse_*` aliases accepted and `WAYLODE_MCP_EXPOSE_LEGACY=1` to advertise them — and 12 `devmap_*`, or 74 with `WAYLODE_MCP_NO_DEVMAP=1`), 4 prompts and 12 `waylode://`
  resources (10 facets, a manifest and a health document; `gitpulse://` alias). The Git-backed read tools work in any MCP client for repositories you have trusted, that sit in a trusted folder, or that are inert (their own Git setup runs no program; the task board, reads included, still needs trust; beta.1 answers only repositories you trusted in the desktop app); the MCP server never grants trust, and the MCP binary ships inside the app, with no separate download. beta.1 ships 66 tools, as `gitpulse_*`. The prompts are `waylode_preflight` (the repository's state before an agent starts), `waylode_collision_triage`, `waylode_handoff` and `waylode_session_brief`.
  Plugins: Claude Code (MCP, skills, hooks), Codex (MCP, skills, and on `main` a hooks file that delivers peer messages), Antigravity (MCP, skills and hooks; its plugin registers no `PreToolUse` hook, because Antigravity supports one but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes) and Cursor (manifest, plus on `main` a hooks file that delivers peer messages on `sessionStart` and `postToolUse`). The plugin ships 12 skills: a2a, collisions, commit-and-merge, insights, load, merge-prs, merge-train, parallel-tasks, tasks, terminal, worktrees and wrap-up. merge-train includes a Go `failset` tool that separates failures a batch introduced from ones `main` already had (nextest, vitest, `go test`, pytest, Playwright). See the [agents guide](AGENTS_GUIDE.md).
- **Agent reads of shells you opened** (opt-in, off by default): `allow_agent_shell_reads` lets MCP callers
  read secret-scrubbed output from your shell sessions in the same trusted repository.

## 3. Agent guards with Manvi

- **Command gate** on each shell command a Claude Code session runs (Claude Code is the only vendor with a `PreToolUse` hook from Waylode; the Codex plugin names Waylode's shared hooks file (on `main`), which delivers peer messages (`peer-inbox`), and Grok and Cursor get none). Each decision is one of eight
  statuses: `clean` (shown as Allowed), Demoted, Granted, Widened, Degraded, Warned, `denied` (shown as Blocked) or Unchecked
  (`contracts/verdict.schema.json` defines them and the order they are evaluated in).
- **Scope fences**: with a task scope bound, writes into another checkout (`sed -i`, `tee`, `rm`, `mv` and
  similar) are refused.
- **Per-repository trust**: the desktop grants it on macOS, and `waylode-mcp trust <path>` grants it on a headless Linux host (built from source; run by the person in a terminal; `--yes` for a setup script, recorded as scripted; it refuses inside an agent session, which on a same-user host is a speed bump, not a gate). The MCP server never grants it. A repository whose own Git files run no program is inert and needs no approval for Git and the repository read tools (not the task board, which still needs trust); a trusted folder (`waylode-mcp trust --folder <dir>`, or Settings) trusts every repository inside it, and revoking a repository means it always asks.
- **Secret gate** on commits and pushes Waylode makes (`dc-redact`). It does not catch an agent's own raw `git commit`.
- **Pre-operation undo snapshots** (`refs/gitpulse/ops/`) with a compare-and-swap-checked restore, from HEAD moves. For agents they cover Claude Code's gated git commands only, on macOS only, best effort (a command is logged as unsnapshotted if the snapshot deadline is missed); Waylode's own UI git operations snapshot too.
- **Signal Guard** (Claude Code only): refuses a Claude Code agent's `pkill` / `killall` pattern kills that would reach Waylode or an agent session.
- **Limits**: the command gate, the collision hook and Signal Guard cover Claude Code only. Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes, and answering "allow" would override your own approvals), so Antigravity runs without the command gate and edit hook; `waylode-hook` there delivers peer messages, session briefs and notifications. Codex, Grok and Cursor get no Waylode hooks, so their own shell commands are not gated. Git writes made through Waylode's own MCP tools pass the same gate for any MCP client, and Manvi-managed runs (Claude Code, Codex, Antigravity) ask you to approve actions in the app unless you pick a preapproved permission mode. In Claude Code's `bypassPermissions` mode the command gate, the collision ask and Signal Guard report what they would have refused instead of enforcing it; only the host-load refusal and `enforce`-mode claims still deny. A worktree is not an OS sandbox.

## 4. DevCouncil and DevMap code intelligence (*Whale Sonic*)

- **Stacked worktree code graph (`StackedStore`, shipped in beta.1; covers the worktrees Waylode creates for agents):** `stack_lease.json` + sealed (`0444`) `base.sqlite` snapshot + lazy per-worktree Tree-sitter `delta.sqlite` overlays (zero write-on-read; `8 MiB` per-file / `10,000` dirty-file overlay bounds).
- **Map**: navigator, files, symbols, subsystems, docs, doc graph and links (Code → Map).
- **Blast radius** with a rung filter that flags unattributed calls (`walk_incomplete`; per-line reporting is not in this release) (`impact_layered` / `devmap_impact` / `devmap_explore`; History → Diff).
- **Affected tests**, and **CI:local** scoped to them, failing closed to the full suite when index freshness degrades and saying so.
- **Regression suspects** via backward outbound call walk and line-level blame (`waylode_codeintel_suspects`; History → Graph → Suspects).
- **Confidence-tiered dead symbols** (`0.9` act-on vs `0.4` unconfirmed, with exemptions; the `0.9` tier covers Go, Rust and TS/TSX only, and other languages cap at `0.4`), **clones** (`signed_symbols` / `unsigned_symbols` coverage honesty), **trace**, and workspace-wide symbol search through the palette (`:` active repo, `::` all workspace repos; add a `~` suffix to a `::` query for TF-IDF name ranking).
- **Unsaved-edit preview (`devmap preview`):** `waylode-mcp` is intentionally parser-free, so its `devmap_preview` tool returns `available: false` and directs callers to `devmap preview` or the standalone `devmap mcp` server.
- **DevCouncil suite panel and installer** in Settings.
- **Explorer search** through `dcgrep` when a compatible binary is installed (falling back to `git grep --untracked` + `git ls-files`).

## 5. Task board

- Five columns (Backlog, Ready, In progress, Review, Done), swimlanes, WIP limits and filters. Filling a column
  pages in cards until the board holds 2,000, a budget its columns share.
- Cross-repository and saved-workspace boards.
- Quick add, compose from notes, due dates, relations (blocks, depends, related, duplicate) and merging duplicates.
- **Manvi assist**: refine, suggest and field locks.
- **Launch an agent from a card**: model, effort and advisor per launch (where the vendor takes them), in the selected checkout, or in a new worktree when you choose one or that checkout is busy. Each run is a separate tracked attempt; when the agent stops, review it, merge the commit that was verified, or discard it.
- **Verification chips.** `waylode_complete_task(done)` needs a passed Manvi verification for the worktree's
  current head; otherwise the card goes to Review.
- **GitHub issue to task** and an archive dock with a Deleted view.
- **Review gate** (opt-in, off by default, per repository; beta.1 and `main`): see section 2.
- **Agents file tasks over MCP**, with duplicate gating, `expected_revision` protection and
  `waylode_import_tasks` to load Markdown task briefs (`tasks/*.md`) and `waylode_merge_tasks` to fold duplicate cards into one.

## 6. Remote and GitHub

- **Pull requests**: view, review, approve, merge, check out, open as a worktree, create.
- **Issues**, and issue to task.
- **Actions**: workflows, runs, dispatch, rerun, cancel and timelines.
- **Releases** and tag publishing with a preflight.
- **Firebase App Hosting** rollouts.
- **GitHub avatars** on the graph.
- **Dependabot and code-scanning alerts**, in Health.

## 7. Git client

- **Commit graph** with a lane solver, avatars and hover cards. A synthetic 100,000-row history takes about
  41 ms to lane-solve and about 58 ms to assemble (minimum timings; [performance notes](PERFORMANCE.md)).
- **Branch stack tree**: stacked branches as a tree, with `git replay` ODB stack restacking (parent-before-child with disjoint-dirty fast path and rollback), on `main`, from the Work view's stack viewer.
- **AIMD batched Land Queue / Merge Train**: lands several branches in one atomic update. The engine, the desktop command `cmd_worktree_merge_batch` and the `waylode-worktree land-batch` CLI are on `main` (not in beta.1); they use `ObjectQuarantine` `git merge-tree --stdin`, SQLite WAL FIFO tickets and green-ref hooks. With `verify_in_scratch`, the combined candidate is checked out in scratch and the repository's CI steps run against it; a failing or step-less check refuses the landing. The desktop batch merge turns it on; the MCP tool defaults it off. The batch UI and the MCP tool are coming in 0.2.0.
- **Conflict proposals**: the plumbing under `refs/gitpulse/proposals/` (`ProposalSweeper`, `decide_land` safety gating, `cmd_load_conflict_proposal` / `cmd_build_resolved_proposal_tree` / `waylode-worktree proposals`) lists and sweeps proposals, but no shipped path creates one yet.
- **Diff**: split or unified, word diff, image diff, a History rail, and Shift-click range compare.
- **Hunk and line staging**, a commit composer, and Apple Intelligence commit drafting on macOS 26 or later.
- **3-way conflict editor**, which leads Overview while a merge is parked.
- **HEAD moves (reflog)** with undo.
- **Cherry-pick, revert, reset, interactive rebase, stash, remotes and submodules.**
- **Branch and tag cleanup** with tip backups and one-click restore.

## 8. Files and code

- File tree with git status, a virtualized viewer, and editing with compare-and-save.
- Markdown through MarkDev, plus media and hex viewers.
- **Blame** toggle with a code-age timeline.
- **Repository-wide content search** (Code → Explorer, the contents toggle in the search field) that reports capped or cancelled results.
  There is no separate chord for it: `⌘F` searches the open file in Code, and searches commits elsewhere.

## 9. Insights

- **Pulse**: heatmap, rhythm, punch card, code age, DORA, hotspots, knowledge map and period compare.
- **Coverage**: 7 formats parsed (LCOV, Cobertura, Go cover, Istanbul, SimpleCov, JaCoCo, Clover). A
  coverage.py `.coverage` database is detected but not parsed; the panel asks you to export `coverage.xml` or `lcov.info`.
- **Health**: 13 sections (summary, plan, vulnerabilities, Dependabot, code scanning, secrets, issues,
  outdated packages, packages, code graph, dead code, terminal incidents and host load).
- **Secrets scan** runs in-process; Kingfisher is an optional second opinion on an explicit Rescan.
- **Storage and hygiene**: commit-graph write, a cache inventory and a build cleaner.

## 10. Load scheduler

- **Memory-pressure governor**: refuses an agent launch (it is refused, not queued) under memory pressure, swap, compressor
  or low disk by default, and says which input; a human-only **Admit anyway** overrides it (it lasts two minutes, after a system dialog). The governor's pressure verdict in the command gate and its load line in the session brief have shipped.
- **Pressure relief** (on `main`, not in beta.1; default on; macOS-tested): on sustained memory pressure it lowers the priority of running agent process trees. If pressure keeps rising it pauses (`SIGSTOP`) the heaviest build subtree of a Waylode-launched session in a trusted repository, and resumes it when memory recovers. **Health → Host load → Memory protection** shows it and lets you pause, resume or end a tree.
- **Load-gate hook** (Claude Code; beta.1 and `main`): refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode), plus a shared spawn budget for git.
- **Build leases**: slots and a queue for heavy builds, a wrapper on the agent's `PATH` (sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix), and the queue
  position on the terminal pill.
- **Idle agent sessions** are classified and can be parked with one click (Claude Code and Antigravity sessions Waylode launched).
- **Resource profile** that sizes GPU contexts and caches to the machine.
- **Host-load section** in Health, a pressure dot in the status bar, and a strip with CPU, GPU, memory,
  thermal and storage indicators and a live-graph popover.

## 11. Terminal

- A dock beneath every view (`` Ctrl+` ``), per repository and expandable.
- Tabs, **nested splits** (rows and columns, up to 8 panes) and split groups, tab and session search, Find
  and text size.
- Sessions grouped by repository in the session list.
- **Sessions that survive reload and app quit** (`waylode-ptyd`, protocol 5 on `main`, 4 in beta.1), with transcript recovery, hooked/screen permission prompt detection (`needs_input`), and resume, on Unix.
- **Agent child spawn flags & shell-scoped port probe**: `waylode_terminal_spawn` (macOS only) accepts `model`, `mode` (`inspect`/`ask`/`edit`/`auto_review`/`preapproved`), and repo-relative `settings` (claude or agy only) for agent children; dev servers launched through an agent's shell remain visible in port probing while agent CLI listeners stay excluded.
- WebGL rendering, synchronized output and Unicode 11. Command blocks (OSC 133).
- **Browser pane** for localhost dev servers, which agents can open (macOS).
- Select-to-copy, OSC 52, "Copy last command output", "Run in new split shell", launcher icons and per-tab counts.
- Status-bar terminal pill and a shortcut guide.

## 12. Customization

- 21 theme presets on `main` (17 in beta.1; the 4 Cobalt **Way-Arc** brand presets — *Waylode Cobalt*, *Waylode Lodestar*, *VBCR Oxblood*, *Waylode Gilded* — are on `main`, not in beta.1), a My themes shelf (24), and import and export.
- 3 brand logo styles (*Way-Arc*, *Folded Ribbon*, *Lode Compass*) and 4 brand logo palettes (*Cobalt*, *Lodestar*, *Oxblood*, *Gilded*), on `main`, not in beta.1.
- 11 built-in wallpapers plus your own image, glass appearance, and opt-in wallpaper motion.
- **Command palette** with 8 modes (`>` `/` `%` `#` `@` `:` `::` `?`) opened with `⌘K`; `~` is a suffix on `::` queries, not a mode.
- Settings sections with search, and a status bar that is full, minimal or hidden. On `main` (not in beta.1), a **Features** section turns views, sections and background work off, closing every door to them.
- **9-step Interactive Walkthrough** (on `main`; beta.1 has a 6-step walkthrough) (**Help → Guided Walkthrough…** or **Settings → Appearance → Guided walkthrough**): opens on first launch with clickable chapter pills (*Welcome*, *Repository & Trust*, *Five Views & 11 Lenses*, *Workspace — Fleet/Agents/Terminal Dock*, *Shared Task Board*, *Connect Agents & Optional Tools*, *Privacy & Permissions*, *Command Palette & Power Tips*, *Ready Checklist*), live spotlight targets, `gitpulse.product-tour.v1` persistence, and **Help → Set Up Optional Tools**. See [Onboarding & permissions](ONBOARDING.md).

## 13. Platform

- **Tested on macOS only.** beta.1 is macOS only (dmg, app.tar.gz and SHA256SUMS): CI is configured for five targets
  (macOS universal, Linux x64 and arm64, Windows x64 and arm64), but nothing for Windows or Linux is published or tested. macOS builds are ad-hoc signed
  and not notarized.
- The Windows code includes a process scan (untested). Where a platform has no scan, some live agent sessions show as unknown rather than zero.
- Five core binaries: `waylode`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd` and `wayloded`, with legacy `gitpulse*` compatibility links. `waylode-worktree` and `waylode-rustc` are built from source in `crates/waylode-worktree` and are not in release builds; `waylode-worktree` is the Land Queue's CLI.
- **Privacy & Permissions panel** (**Help → Privacy & Permissions…** or **Settings → Privacy & Permissions**): live App Bundle & App Translocation diagnostic, Developer ID vs. ad-hoc TCC persistence guidance, macOS permissions table with System Settings deep links (asks for no macOS permissions at launch), Trusted Repositories management & revocation (`.git` path, inode, and birth-time bound), and Capabilities Waylode does not request (never requests Camera, Microphone, Screen Recording, Accessibility, or Contacts/Calendar/Photos). See [Onboarding & permissions](ONBOARDING.md).
- Local-first: repository and task state stay on your machine, with no analytics dependency added (full network audit pending). Git remotes, GitHub, release checks you opt
  into and configured agent providers use the network; see [Security](SECURITY.md).

## Coming

These are not in the app today.

- The Land Queue's batch-landing UI and MCP tool (the engine, desktop command and CLI are on `main`).
- Two-way GitHub issue sync with an opt-in, confirmed outbox (the engine is in beta.1 and `main`; nothing in the app calls it yet).
- A cross-repository execution queue and DAG task planning.
- Notifications on Windows and Linux, and CI and due-date reminders.
- Browser pane element-to-source mapping, then a Chromium driver.
- User-defined keyboard shortcuts and internationalization groundwork.
- "Ask Manvi to organise the board".
- Posting `devcouncil verify` results to GitHub.
- Published Windows and Linux builds and test passes, so each can move from "configured in CI" to "tested". Notarized macOS builds.

## Waylode Primary (free)

**Waylode Primary** (`MIT OR Apache-2.0`, public `bharathvbcr/GitPulse`) is free with zero sign-in: all local ADE features, local DevCouncil (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, public OSS PR Gate), local Manvi (harness, policy enforcement, an Anthropic spend cap with `manvi budget`), local MarkDev, and BYOK model keys. Beta.1 has no remote execution. On `main`, Mavi (Claude Code conversations) can run on your SSH hosts, and an off-by-default, CLI-only (`wayloded --relay`) remote-approval relay exists for paid tiers. Runners on your own machines, a secrets vault and Jira/Trello integrations are planned for the free tier and are not in this release.
