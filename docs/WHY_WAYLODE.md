# Why Waylode

[Documentation index](README.md) · [Features](FEATURES.md) · [Agents guide](AGENTS_GUIDE.md) · [Migrating from Conductor](launch/MIGRATING_FROM_CONDUCTOR.md)

The three [comparison tables](#comparison-agent-workbenches) are drawn from the [parity matrix](parity/README.md), which cites a dated source for every claim. The rest of this page was checked by hand on `2026-11-27` and `2026-11-28` against `main` at `03c546fdc` and each product's official documentation, changelog or public repository (see [Sources](#sources-verified-2026-11-27) and the [Whale field guide](launch/WHALE_FIELD_GUIDE.md)). That is ahead of the [`v0.2.0-beta.1`](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) pre-release, which still uses the pre-rename names for the app and binaries. Where the text and the tables disagree, trust the tables.

## A workspace, not a chat window

Waylode (also called "Whale") is built for the agentic era. It gives the same information and the same tools to the people and to the agents doing the work.

Most agent apps are organised around a chat transcript: one agent, one conversation, and you scroll to find out what happened. Waylode is organised around the work itself: repositories, worktrees, tasks, sessions, code and machine load. It shows that state to you in the UI, and to your agents through the same facts over MCP (118 tools: 105 `waylode_*` and 13 `devmap_*`, or 105 with `WAYLODE_MCP_NO_DEVMAP=1`, plus 4 prompts and 17 resources (15 facets, a manifest and a health document); beta.1 ships 66 tools under `gitpulse_*` names). Git-backed reads work in any MCP client for repositories you have trusted or whose own Git setup runs nothing (beta.1: only repositories you trusted in the desktop app); the MCP binary ships inside the app. Five of them, `waylode_thread_*`, are listed only once delegation by agents is turned on, which is off by default.

| Chat-centred agent apps | Waylode |
|---|---|
| One transcript per agent; history is scroll-back | One live map of every repository, worktree, task and session (*Whale Pod*) |
| The agent sees the code it opened | Agents query the stacked code graph, collisions and tasks (`waylode_insights`, `devmap_*`); load is shown in the app |
| Agents work alone | Agents claim files, message peers (Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs; *Whale Song*) and file tasks for each other |
| You read what the agent says it did | You see what it changed: WAL ledger, provenance, opt-in turn checkpoints (macOS), diffs, and an opt-in review gate (off by default, per repository) before an attempt's commits can merge |
| The machine is invisible | The Host-Load Governor shows the machine's state and acts on it, including, on `main` (not in beta.1), pausing the heaviest build tree under sustained memory pressure |

The chat-centred tools are good at what they do. This is a difference in what each is organised around, not a claim that they are only chat.

### Where Waylode sits

Claude Code, Codex, Antigravity, T3 Code, VS Code and Cursor are agents, or editors that host agents. Waylode is the layer above them. It does not replace Claude Code, Codex, Antigravity or Grok. It launches them (and Manvi), watches them and lands their work; the command gate and the edit hook cover Claude Code, and other agents only in part. The case for it appears when you run 4–10 agents across several repositories at once:

1. **You lose the map (*Whale Pod* · Fleet & Agents Tree).** Which agent is in which repository and worktree, and which one is waiting for you? Waylode shows the live sessions it can detect, including Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil and Manvi sessions it did not launch (not Grok), in one collapsible tree beside Fleet (`⌘⇧F`). If a crash or reboot cuts sessions off, an app-wide notice lists them and "Reopen all" relaunches the Claude Code and Antigravity ones with resume, parents before children (on `main`, not in beta.1).
2. **Agents collide (*Whale Song* · A2A Peer Bus & 3-Layer Radar).** Two agents edit the same file in different worktrees. The 3-layer CSR/ODB collision radar (on demand, via `waylode_worktree_radar`), file claims, and the Claude Code `PreToolUse` edit hook flag it before the merge does. Agents message each other over a peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_*`), with structured asks (`waylode_inbox_*`, any MCP client), worktree lane messages, and **Send to agent** (a live Claude Code or Antigravity session, or a Manvi managed run).
3. **Agents do damage.** They run commands outside their checkout, commit secrets or force a reset. For Claude Code sessions, Manvi's command gate (eight statuses in Waylode), the edit hook and Signal Guard apply (the gate refuses hard rules such as force push or a path outside the checkout; unless the checkout is bound to a task scope, other commands outside its allowlist, `rm -rf /` included, run without a notice); Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes), so Antigravity runs without the command gate and edit hook; the Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did; Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin; Grok gets none. Person-granted inode-bound repository trust and the `dc-redact` secret gate on commits and pushes Waylode makes (not an agent's own raw `git commit`) are not tied to one agent. CAS pre-operation undo snapshots (`refs/gitpulse/ops/`) cover Claude Code's gated git commands (macOS only, best effort; a missed deadline is logged as unsnapshotted) and a few of Waylode's own operations: force-moving a branch, creating an orphan branch, resolving conflicts in bulk, restacking and restoring a checkpoint.
4. **Agents do not know the code (*Whale Sonic* · DevMap Code Graph).** For the worktrees Waylode creates for agents, `StackedStore` (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy Tree-sitter `delta.sqlite` overlays; shipped in beta.1) lets DevMap give them and you layered blast radius (flagging unattributed calls via `walk_incomplete`), backward regression suspects, confidence-tiered dead symbols (`0.9` act-on vs `0.4` unconfirmed; the `0.9` tier is earned only for Go, Rust and TS/TSX, other languages cap at `0.4`), and affected tests with scoped `CI:local`. Reads run in-process; building the index and the `delta.sqlite` overlays needs the separately installed `devmap` CLI.
5. **The laptop melts.** Several parallel `cargo build`s at once leave you a beachball. The Host-Load Governor refuses a terminal or task agent launch (it is not queued; Manvi threads are not checked yet) under memory pressure, swap, compressor or low disk by default, with a human-only **Admit anyway** (it lasts two minutes, after a system dialog), queues heavy cargo/go builds for slots (the lease wrapper is in sessions Waylode launched and in Claude Code sessions with Waylode's hook; Unix), parks idle Claude Code and Antigravity sessions Waylode launched, and isolates background spawns under macOS QoS. A load-gate hook also refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode). On `main`, pressure relief also lowers the priority of running agent process trees and, if memory keeps worsening, pauses the heaviest build subtree of a Waylode-launched session in a trusted repo, resuming it when memory recovers.
6. **You still need Git.** The lane-solved commit graph, `git replay` branch stack tree (on `main`, from the Work view's stack viewer), diffs, 3-way conflicts, an AIMD batched Land Queue (`git merge-tree --stdin`; Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main`), opt-in turn checkpoints (macOS), reflog, pull requests and Actions are in the same window, not a second app.

Every tool before this assumed one person, one checkout and one terminal. Waylode assumes many agents, many worktrees and many repositories, with a person supervising.

### What this does and does not claim

We compare capabilities, not prices: every agent here needs its own plan or API key, whichever workspace runs it. We have not found another agentic workspace that puts a full Git client with a pure-ODB batch lander, an AST code graph across stacked worktrees, cross-vendor agent messaging, agent guards, a load scheduler, and a verification-gated task board that agents write to in one app. "Have not found" is the claim, not "none exists". Some pieces exist elsewhere on their own: cross-vendor agent messaging (Conductor since v0.95.0, Warp's parent and child messaging including third-party agents since 2026.11.19, MCP Agent Mail; Cursor Projects coordinators message each other, and Codex CLI has an agent mailbox since 0.171.0), an MCP server (Conductor since v0.82.0, GitKraken's command-line tool), blast radius with affected tests over MCP (codebase-memory-mcp, CodeGraph), agents filing tasks (Vibe Kanban's MCP server, whose issue tools need a self-hosted Vibe Kanban cloud, and Beads; Cursor Projects has a shared task list and board) and hosted merge queues (GitHub, Graphite, Mergify). What we did not find anywhere on `2026-11-28`: collision warnings that check the call graph, one code index shared across worktrees with each worktree's uncommitted edits layered on top, local pre-push batch landing of agent branches, documented load-based admission before an agent starts with a human override (Conductor's v0.96.0 fix note shows it already gates starting subagents and new chats on memory pressure, but we found no documented feature with a human override), and a built-in `done` gate on passed verification.

### Platforms

Waylode is hand-tested on macOS only. beta.1 is macOS only; beta.2, not yet published, adds Windows and Linux installers, which CI builds and tests but nobody has hand-tested (the Windows process scan is also untested). Do not read them as supported yet.

### Architecture, measured OSS parity, and desktop footprint harness

Waylode is a Rust core on the system webview (Tauri 2), with no bundled Chromium. T3 Code's desktop app, Claude Desktop, VS Code, Cursor, the Codex app (hosted in the ChatGPT desktop app), Conductor (Electron since v0.95.0, Tauri before) and GitKraken Desktop are Electron apps (sources below). We still publish no unverified size, memory or speed claim against commercial Electron apps that require paid accounts or non-reproducible installs; instead, reproducible open-source CLI and desktop startup/memory harnesses (`scripts/bench-competitor-parity.mjs --require-waylode`, `scripts/bench-startup.mjs`, and `scripts/bench-idle-soak.mjs --live-footprint`) are started by hand on the Tier 2 `dedicated-macos-aarch64` runner (zero paid accounts or credentials).

#### CI-attested open-source competitor parity (`scripts/bench-competitor-parity.mjs`)

<!-- perf-table:start competitor-parity -->
- **Status**: `pending attestation` — Awaiting fresh Tier 2 CI run on dedicated-macos-aarch64 (local-laptop timings are no longer reused).
- **Required attested coverage**: `waylode status --json`, `waylode commit-graph --limit 2000 --json`, `git status --porcelain=v2`, `git log --topo-order -n 2000`, and runnable headless OSS competitors (`git-town`, `gix`) with interleaved A/B `noise_floor_ns` and full dispersion.

| Host class | CI Run | Commit | Load1 | Row | n | min-of-N | p50 | p95 | spread | noise floor | output bytes |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `dedicated-macos-aarch64` | pending attestation | — | — | _Awaiting fresh Tier 2 CI run on dedicated-macos-aarch64 (local-laptop timings are no longer reused)_ | — | — | — | — | — | — | — |

_Generated by `node scripts/generate-perf-docs.mjs` from CI-attested schema-2 manifests in `docs/perf-snapshots/*.json`. Full methodology lives in [docs/PERFORMANCE.md](PERFORMANCE.md)._
<!-- perf-table:end -->

On dedicated Apple Silicon (`dedicated-macos-aarch64`), the manually started Tier 2 job in `.github/workflows/benches.yml` runs `scripts/bench-competitor-parity.mjs --require-waylode --rounds 7`, `scripts/bench-startup.mjs --rounds 7`, and `scripts/bench-idle-soak.mjs --live-footprint` (capturing live `footprint -v` `phys_footprint_bytes` and `WebKit Malloc` deltas) alongside the 39-benchmark full-mode (`N=7`) suite and emits a single schema-2 attested manifest.

## Six capabilities other ADEs lack (or don't combine)

Chat-first and single-vendor ADEs work well for one agent in one checkout, and break down when you run **4–10 parallel agents** across repositories: transcripts serialize what is actually a parallel worktree graph, agents on different vendors rarely share one view of who is editing what, uncoordinated `cargo build` or test runs exhaust RAM, and merging 4–10 branches falls back to manual terminal cleanup. Across the products we checked on `2026-11-27` and `2026-11-28` (listed below and in the [Whale field guide](launch/WHALE_FIELD_GUIDE.md)), none combined these six capabilities in one local-first native window (the Land Queue's engine, CLI, `waylode_worktree_merge_batch` MCP tool and Worktrees panel button are on `main`, not in beta.1):

1. **Code Index Integration (*Whale Sonic* · DevMap `StackedStore`)** — For the worktrees Waylode creates for agents: linked in-process via `stack_lease.json`, a sealed (`0444`) `base.sqlite` snapshot, and lazy per-worktree Tree-sitter `delta.sqlite` overlays of each worktree's changes (zero write-on-read; `8 MiB` per-file / `10,000` dirty-file overlay bounds). Exposes layered blast radius (`impact_layered` / `devmap_impact`) that flags unattributed calls (`walk_incomplete`), backward regression suspects (`waylode_codeintel_suspects`), confidence-tiered dead symbols (`0.9` act-on vs `0.4` unconfirmed), affected tests + scoped `CI:local` (failing closed to the full suite when freshness degrades), and `:` / `::` palette symbol search (append `~` to a `::` query). Shipped in beta.1. *Why others break:* grep and embeddings miss call-graph edges and either re-index every worktree or drift stale across parallel checkouts. Open-source MCP servers (codebase-memory-mcp, CodeGraph) offer blast radius and affected tests, and CodeGraph's default `explore` tool already includes a blast-radius summary, but none of the major ADEs we checked documents blast radius with affected tests for its agents (VS Code's `#usages` tool covers references and implementations only), and no tool we checked layers each worktree's uncommitted edits over one shared index (codebase-memory-mcp indexes linked worktrees as separate projects).
2. **A2A Peer Bus & 3-Layer Collision Radar (*Whale Song*; session discovery from *Whale Pod*)** — Live process/registry discovery (`waylode_sessions`) of Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil and Manvi sessions Waylode did not launch (not Grok); a local `0600`-flocked peer mailbox for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_register`, `_peers`, `_send`, `_inbox`, `_wait` up to 45s via file-watch, FSEvents on macOS), structured asks for any MCP client (`waylode_inbox_post`, `_read`, `_withdraw`), a worktree lane bus (`waylode_worktree_send_message` / `_inbox`), **Send to agent** (a live Claude Code or Antigravity session, or a Manvi managed run), and 3-layer collision detection (Layer 1 declared/observed file and symbol claims via `waylode_worktree_claim`/`_release`, Layer 2 1-hop CSR call-graph semantic overlap, Layer 3 ODB `git merge-tree` of committed work), which agents check on demand (`waylode_worktree_radar`). Messages arrive in the session without polling for Claude Code and Antigravity sessions Waylode launched (the delivery hook leaves sessions it did not launch); Manvi managed runs receive them through Manvi, and Codex and Cursor sessions get them at hook boundaries (`peer-inbox`, on `main`) and can poll with `waylode_agent_inbox` / `_wait`. `waylode_merge_conflicts` predicts, with `git merge-tree` (git 2.38+), which pairs of worktrees on different commits will conflict (pre-filtering provably disjoint pairs via a changed-file inverted index and checking up to 8,128 overlapping candidate pairs), and `waylode_landed` reports whether and how a commit reached base. Separately, the Claude Code `PreToolUse` hook asks before an edit to a file another worktree has uncommitted changes to, unless DevMap shows the edits touch different symbols or the index is stale (then it only informs). On `main` (not in beta.1), the Claude Code collision hook also guards a shared checkout: another live session's claim from the last 5 minutes asks by default, `enforce` denies even in bypassPermissions, and `off` is advisory. The automatic warning exists only in Claude Code; for other agents the radar is on demand. *Why others break:* worktree isolation alone only hides overlapping edits until merge time. Cross-vendor agent messaging is not unique to Waylode: Conductor (v0.95.0) lets Claude Code, Codex, Cursor or OpenCode agents start and message other agents' chats, Warp has durable parent and child messaging that includes third-party agents (2026.11.19), Cursor Projects coordinators message each other (Cursor agents only), Codex CLI has an agent mailbox (0.171.0, 2026-11-20), and MCP Agent Mail offers a cross-vendor mailbox with advisory path-glob reservations enforced by a commit hook. What Waylode adds is a local file-backed bus usable from any MCP client, edit-time collision checks, and call-graph overlap. A collision warning that checks the call graph, not just file paths, was **not found** in the products we checked. Waylode's "A2A Peer Bus" is a local feature; it does not implement the Linux Foundation A2A protocol.
3. **Pure-ODB Merge Train & `git replay` Stack Restacking** *(engine, Worktrees panel button, CLI, and `waylode_worktree_merge_batch` MCP tool on `main`; not in beta.1)* — AIMD batched Land Queue (`cmd_worktree_merge_batch` / `waylode-worktree land-batch` / `waylode_worktree_merge_batch`) executing `ObjectQuarantine` `git merge-tree --stdin` with SQLite WAL FIFO tickets and green-ref hooks, landing several branches in one atomic update; `verify_in_scratch` is on by default in MCP and cannot be turned off for a protected branch, and the batch path does not verify each branch. The CLI and `waylode_land_proposals` can list and sweep conflict proposals under `refs/gitpulse/proposals/`, but no shipped path creates one yet. `git replay` branch stack restacking (on `main`, from the Work view's stack viewer) runs parent-before-child with rollback; it needs Git 2.53, and linked worktrees have to be clean. *Why others break:* landing 4–10 finished worktrees manually—or colliding on disk checkouts—turns parallel coding into serial merge babysitting. Hosted merge queues (GitHub, Graphite, Mergify) batch PRs and test the combined batch on the server after push; Waylode's `verify_in_scratch` is opt-in rather than automatic. Local, pre-push batch landing of agent worktrees was **not found** in the agent workspaces we checked.
4. **Load & Agent Scheduler (Host-Load Governor & APFS CoW Worktrees)** — Terminal and task agent launches refused, not queued, under memory pressure, swap, compressor or low disk by default, with a human-only **Admit anyway** override (two minutes, after a system dialog); build slot leases and a queue for heavy cargo/go builds (in sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix; showing queue position on the terminal pill), one-click parking of idle Claude Code and Antigravity sessions Waylode launched, pressure relief on `main` (default on: lowers the priority of running agent process trees on sustained memory pressure and, if it keeps worsening, pauses with `SIGSTOP` the heaviest build subtree of a Waylode-launched session in a trusted repo, resuming it when memory recovers; Health → Host load → Memory protection lets you pause, resume or end a tree; macOS-tested), a load-gate hook that refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode) (beta.1 and `main`; Claude Code only), macOS `PRIO_DARWIN_PROCESS` background QoS isolation + shared git spawn gate, live CPU/GPU/memory/thermal/storage host-load strip, and APFS `clonefile` `node_modules` / `target` dependency caches (one cloned `target` held `1.8 MB` private bytes out of `66 GB` logical vs a `26.7 GB` cold build on Waylode's repo; single manual observation on 2026-11-14, not an automated benchmark baseline). *Honest credit:* `worktrunk` already ships APFS `clonefile` CoW caches cleanly in a focused Rust CLI. *Why others break:* several parallel `cargo build` or test runs thrash RAM/swap and beachball the machine. Claude Code's supervisor stops idle sessions once memory stays low, Codex caps thread counts (`agents.max_concurrent_threads_per_session`) and Jules caps them too, and Conductor has a resource-usage inspector (and a v0.96.0 fix note shows starting subagents and new chats is gated on memory pressure); as documented, these act after the fact, by a fixed number or without a documented override. Documented admission control with a human override, before an agent or build starts, was **not found** in the products we checked.
5. **Verification-Gated, Agent-Writable Task Board** — Five-column cross-repository and saved-workspace Kanban board (Backlog, Ready, In progress, Review, Done; paging up to 2,000 cards shared per fill), one-click agent launch from any card, `waylode_add_task` with duplicate gating and `expected_revision` optimistic concurrency protection, `waylode_import_tasks` (Markdown briefs) and `waylode_merge_tasks` (fold duplicates), `waylode_kickoff_agent` (posts a handoff thread, registers file claims and moves the card to In progress, skipped when there is no board; with its `spawn` argument it also starts a `claude`, `agy` or `codex` lane in a Waylode terminal, with the app running; without `spawn` it starts no agent), and `waylode_complete_task` requiring passed Manvi verification on the worktree's current `HEAD` (otherwise routing to `Review`). A task run is an attempt that gets its own worktree when you choose one or the checkout is busy (a plain dock launch runs in the current checkout): review it, merge the commit that was verified, or discard it; with the opt-in review gate on for a repository (off by default), an attempt's commits cannot be merged or cherry-picked until a person records a review. *Why others break:* out-of-scope discoveries get buried in chat transcripts, and agents mark tasks done on stale or unverified trees. Agents can file tasks elsewhere (Vibe Kanban's MCP server, whose issue tools need a self-hosted Vibe Kanban cloud, and Beads), Cursor Projects (3.26.13+) has a coordinator that starts agents with a shared task list and board, Conductor groups workspaces by status (Backlog to Done) and lets agents create workspaces and set their status (v0.95.0), and Claude Code's `TaskCompleted` hook can block completion if you write the hook yourself. A built-in `done` gate on passed verification of the current `HEAD` was **not found** in the products we checked.
6. **Manvi Guards, Provenance & Full Native Git GUI in Rust/Tauri 2** — Manvi's command gate (eight statuses in Waylode) (`clean`, `denied`, `granted`, `demoted`, `widened`, `degraded`, `warned`, `unchecked`), enforced through the `PreToolUse` hook for Claude Code sessions (Waylode's Antigravity plugin registers no `PreToolUse` hook, because Antigravity supports one but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes; the Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did; Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin; Grok gets none), `HostScope` checkout fences, person-granted `.git` path/inode/birth-time trust, the `dc-redact` secret gate on commits and pushes Waylode makes (not an agent's own raw `git commit`), Signal Guard (refuses Claude Code agents' `pkill`/`killall` pattern kills that would reach Waylode or an agent session), CAS pre-op undo snapshots (`refs/gitpulse/ops/`; Claude Code's gated git commands, macOS only, best effort, and some of Waylode's own operations), opt-in Turn Checkpoints (off by default; Linux and Windows on `main` only — toggle **Settings → Agents → Agent safety and checkpoints** or **Enable turn checkpoints** in the Turn checkpoints panel: Claude Code at turn start and end, Antigravity at turn end, local Manvi threads with a switch of their own on `main`; capture and `waylode_turn_checkpoints` in beta.1, plus in-app list, diff, guarded **Restore** button with dirty-tree confirmation and pre-restore undo snapshot, and `waylode_checkpoint_restore` on `main`; `refs/gitpulse/turns/`), WAL event ledger + provenance (`waylode_ledger_events`, `waylode_provenance`), persistent `waylode-ptyd` (protocol 6) + localhost Browser pane, and a lane-solved native Git GUI (`34.51 ms` linear / `22.94 ms` merge-heavy lane solve and `57.94 ms` assembly on 100k synthetic commits on `local-macos-aarch64`; git walk, `28.20 ms` serialize, and `137.45 ms` decode are separate — see [PERFORMANCE.md](PERFORMANCE.md)). *Why others break:* Electron chat/editor shells lack a full commit graph, reflog, CAS undo, WAL provenance, and deterministic 8-status command gating, while native Git GUIs lack agent orchestration, code graphs, and load governors.

## Comparison: agent workbenches

These three tables are drawn from the [parity matrix](parity/README.md), where every claim has a source and the date it was read. Follow a product's name for its evidence.

✅ yes · ◐ partial · ❌ the source rules it out · **?** not found in the pages read, which is not a no · **†** on Waylode's `main` branch but in no published release, so not available to you yet.

The tables are shorter than the matrix, but they always include every row where Waylode is behind a product shown.

On speed, Waylode is behind. We measured it on Linux against Sublime Merge and lazygit, the only two of these products we have run so far:

- **Opening a repository:** Waylode's commit list took 2.4 s on a small repository and 32.5 s on the Linux kernel. Sublime Merge took 0.42 s and 0.61 s, lazygit 0.14 s and 24.5 s.
- **Scrolling:** about 17 frames per second against more than 60, on a machine without a graphics card.
- **Memory:** 694 MB on the small repository against 125 MB and 43 MB. On the Linux kernel it used 1.5 GB, less than Sublime Merge's 1.8 GB and more than lazygit's 0.7 GB.

[The full run](parity/runs/2026-12-25-linux.md) has every number and its limits.

<!-- BEGIN GENERATED: parity-workbenches -->
| Area | Capability | [Waylode](parity/MATRIX.md#waylode) | [T3 Code](parity/MATRIX.md#t3-code) | [Orca](parity/MATRIX.md#orca) | [Conductor](parity/MATRIX.md#conductor) | [Cursor (now Grok Build Desktop)](parity/MATRIX.md#cursor) | [Claude Code Desktop](parity/MATRIX.md#claude-code-desktop) | [Codex app (ChatGPT desktop app)](parity/MATRIX.md#codex-app) | [Vibe Kanban](parity/MATRIX.md#vibe-kanban) | [Warp](parity/MATRIX.md#warp) |
| --- | --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Git workflows** | Built-in conflict editor | ✅ | ? | ✅ | ◐ | ◐ | ? | ? | ◐ | ? |
|  | Stacked branches | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ | ? | ? |
|  | Submodules and Git LFS | ◐† | ◐ | ? | ? | ? | ? | ? | ? | ? |
|  | Several repositories in one window | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| **Commit graph** | Multi-branch commit graph | ✅ | ? | ? | ? | ? | ? | ? | ? | ? |
| **Pull request review** | Create a pull request | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Review in the app | ✅ | ✅ | ✅ | ✅ | ◐ | ? | ✅ | ◐ | ? |
|  | Show CI checks | ✅ | ✅ | ✅ | ✅ | ◐ | ✅ | ✅ | ? | ? |
|  | Merge a pull request | ✅ | ✅ | ✅ | ✅ | ✅ | ◐ | ? | ? | ? |
|  | More than one host | ◐† | ✅ | ✅ | ? | ✅ | ✅ | ✅ | ✅ | ◐ |
| **Parallel agents** | Run agents in parallel | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Isolated checkout per agent | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Agents from several vendors | ✅ | ✅ | ✅ | ✅ | ? | ❌ | ❌ | ✅ | ✅ |
|  | Agents message each other | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ | ✅ |
|  | Warn before edits collide | ◐ | ? | ? | ? | ? | ? | ? | ? | ? |
|  | Task board | ✅ | ? | ✅ | ◐ | ✅ | ◐ | ? | ✅ | ? |
|  | Agents file follow-up tasks | ✅ | ◐ | ✅ | ? | ✅ | ◐ | ? | ✅ | ? |
|  | Run with the computer off | ◐† | ◐ | ◐ | ✅ | ✅ | ✅ | ✅ | ◐ | ✅ |
|  | Launch gate on machine load | ✅† | ? | ? | ? | ? | ◐ | ◐ | ? | ◐ |
|  | Land several branches together | ✅† | ? | ? | ? | ? | ? | ? | ? | ? |
|  | Finds agents it did not start | ✅ | ◐ | ◐ | ◐ | ? | ✅ | ◐ | ? | ? |
|  | Command and policy guard | ◐ | ◐ | ◐ | ◐ | ✅ | ✅ | ✅ | ◐ | ◐ |
| **Agent chat and session experience** | Structured timeline | ✅† | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Approve actions in the app | ✅† | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Queue or steer while running | ✅† | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Resume past sessions | ✅† | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Attach images | ✅† | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Rewind to an earlier turn | ✅† | ✅ | ✅ | ◐ | ✅ | ✅ | ◐ | ✅ | ✅ |
|  | Choose model per session | ✅† | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Review the agent's changes | ✅† | ✅ | ✅ | ✅ | ◐ | ✅ | ✅ | ✅ | ✅ |
|  | Follow from a phone or browser | ❌ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| **Terminal** | Survives an app restart | ◐ | ◐ | ✅ | ◐ | ◐ | ? | ? | ? | ◐ |
|  | Browser pane | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ? |
| **Code intelligence** | Call graph or impact queries | ◐ | ? | ◐ | ? | ? | ? | ? | ? | ◐ |
|  | Search the repository | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ? | ? | ✅ |
|  | Edit files | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ |
|  | Serves its data over MCP | ✅ | ✅ | ? | ✅ | ? | ? | ? | ✅ | ◐ |
| **Accessibility and keyboard** | Screen reader support | ◐† | ✅ | ? | ? | ? | ? | ? | ? | ✅ |
|  | Rebind shortcuts | ◐† | ✅ | ✅ | ✅ | ✅ | ? | ✅ | ◐ | ✅ |
| **Platforms and moving in** | macOS | ◐ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Windows | ❌ | ✅ | ✅ | ❌ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Linux | ❌ | ✅ | ✅ | ❌ | ✅ | ◐ | ◐ | ✅ | ✅ |
|  | Settings sync | ◐† | ◐ | ◐ | ◐ | ◐ | ? | ? | ? | ✅ |
|  | Import from other tools | ✅† | ✅ | ✅ | ✅ | ✅ | ? | ✅ | ? | ✅ |
| **Pricing, licensing and privacy** | Usable at no cost | ✅ | ✅ | ✅ | ✅ | ✅ | ◐ | ✅ | ✅ | ✅ |
|  | Works without an account | ✅ | ✅ | ? | ? | ❌ | ◐ | ✅ | ✅ | ✅ |
|  | Open source | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ | ? | ✅ | ✅ |
|  | Telemetry off by default or can be turned off | ✅ | ✅ | ✅ | ? | ◐ | ◐ | ◐ | ✅ | ✅ |
<!-- END GENERATED: parity-workbenches -->

## Comparison: Git clients

<!-- BEGIN GENERATED: parity-git-clients -->
| Area | Capability | [Waylode](parity/MATRIX.md#waylode) | [GitKraken Desktop](parity/MATRIX.md#gitkraken) | [Tower](parity/MATRIX.md#tower) | [Fork](parity/MATRIX.md#fork) | [Sublime Merge](parity/MATRIX.md#sublime-merge) | [GitHub Desktop](parity/MATRIX.md#github-desktop) | [lazygit](parity/MATRIX.md#lazygit) |
| --- | --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Git workflows** | Stage hunks and lines | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Interactive rebase | ✅ | ✅ | ✅ | ✅ | ✅ | ◐ | ✅ |
|  | Built-in conflict editor | ✅ | ✅ | ◐ | ✅ | ✅ | ◐ | ✅ |
|  | Undo Git operations | ◐ | ✅ | ✅ | ◐ | ✅ | ◐ | ✅ |
|  | Worktree management | ✅ | ✅ | ✅ | ✅ | ◐ | ✅ | ✅ |
|  | Stacked branches | ✅ | ✅ | ✅ | ✅ | ? | ? | ✅ |
|  | Blame and file history | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ◐ |
|  | Submodules and Git LFS | ◐† | ✅ | ✅ | ✅ | ✅ | ◐ | ◐ |
|  | Several repositories in one window | ✅ | ✅ | ✅ | ✅ | ✅ | ◐ | ◐ |
| **Commit graph** | Multi-branch commit graph | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ |
|  | Search or filter commits | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ |
|  | Act from the graph | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Compare two commits | ✅ | ✅ | ✅ | ✅ | ✅ | ◐ | ✅ |
| **Pull request review** | Create a pull request | ✅ | ✅ | ✅ | ◐ | ? | ◐ | ◐ |
|  | Review in the app | ✅ | ✅ | ✅ | ? | ? | ◐ | ❌ |
|  | Show CI checks | ✅ | ✅ | ? | ? | ? | ✅ | ✅ |
|  | Merge a pull request | ✅ | ✅ | ✅ | ? | ? | ❌ | ? |
|  | More than one host | ◐† | ✅ | ✅ | ✅ | ? | ❌ | ◐ |
| **Parallel agents** | Run agents in parallel | ✅ | ✅ | ❌ | ? | ? | ? | ? |
|  | Isolated checkout per agent | ✅ | ✅ | ◐ | ? | ? | ? | ? |
| **Agent chat and session experience** | Approve actions in the app | ✅† | ✅ | ❌ | ? | ? | ? | ? |
|  | Review the agent's changes | ✅† | ◐ | ◐ | ? | ? | ? | ? |
| **Code intelligence** | Call graph or impact queries | ◐ | ? | ? | ? | ? | ? | ? |
| **Performance (reproduced runs only)** | Cold start | ◐ | ? | ? | ? | ◐ | ? | ◐ |
|  | Graph first paint | ◐ | ? | ? | ? | ◐ | ? | ◐ |
|  | Scroll frame rate | ◐ | ? | ? | ? | ✅ | ? | ✅ |
|  | Status refresh | ◐ | ? | ? | ? | ✅ | ? | ◐ |
|  | Memory | ◐ | ? | ? | ? | ◐ | ? | ✅ |
| **Accessibility and keyboard** | Screen reader support | ◐† | ? | ? | ? | ? | ✅ | ? |
|  | Rebind shortcuts | ◐† | ? | ◐ | ? | ✅ | ? | ✅ |
| **Platforms and moving in** | macOS | ◐ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Windows | ❌ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
|  | Linux | ❌ | ✅ | ❌ | ❌ | ✅ | ❌ | ✅ |
|  | Settings sync | ◐† | ◐ | ◐ | ? | ? | ? | ? |
| **Pricing, licensing and privacy** | Usable at no cost | ✅ | ✅ | ◐ | ◐ | ◐ | ✅ | ✅ |
|  | Free for commercial and private repositories | ✅ | ❌ | ? | ❌ | ❌ | ✅ | ✅ |
|  | Works without an account | ✅ | ❌ | ✅ | ? | ✅ | ✅ | ✅ |
|  | Open source | ✅ | ❌ | ❌ | ❌ | ❌ | ✅ | ✅ |
<!-- END GENERATED: parity-git-clients -->

## Comparison: code editors

<!-- BEGIN GENERATED: parity-editors -->
| Area | Capability | [Waylode](parity/MATRIX.md#waylode) | [VS Code](parity/MATRIX.md#vscode) | [Zed](parity/MATRIX.md#zed) |
| --- | --- | :---: | :---: | :---: |
| **Git workflows** | Stage hunks and lines | ✅ | ✅ | ◐ |
|  | Interactive rebase | ✅ | ? | ? |
|  | Built-in conflict editor | ✅ | ✅ | ✅ |
|  | Worktree management | ✅ | ✅ | ✅ |
|  | Stacked branches | ✅ | ◐ | ? |
|  | Blame and file history | ✅ | ✅ | ✅ |
|  | Submodules and Git LFS | ◐† | ◐ | ? |
|  | Several repositories in one window | ✅ | ✅ | ✅ |
| **Commit graph** | Multi-branch commit graph | ✅ | ✅ | ✅ |
| **Pull request review** | Create a pull request | ✅ | ✅ | ◐ |
|  | Review in the app | ✅ | ✅ | ? |
|  | Show CI checks | ✅ | ✅ | ? |
|  | Merge a pull request | ✅ | ✅ | ? |
|  | More than one host | ◐† | ? | ◐ |
| **Parallel agents** | Run agents in parallel | ✅ | ✅ | ✅ |
|  | Isolated checkout per agent | ✅ | ✅ | ✅ |
|  | Agents from several vendors | ✅ | ✅ | ✅ |
|  | Agents message each other | ✅ | ✅ | ? |
|  | Warn before edits collide | ◐ | ? | ? |
|  | Task board | ✅ | ◐ | ? |
|  | Agents file follow-up tasks | ✅ | ? | ? |
|  | Run with the computer off | ◐† | ✅ | ? |
|  | Launch gate on machine load | ✅† | ◐ | ? |
|  | Land several branches together | ✅† | ? | ? |
|  | Finds agents it did not start | ✅ | ◐ | ◐ |
|  | Command and policy guard | ◐ | ◐ | ◐ |
| **Agent chat and session experience** | Structured timeline | ✅† | ✅ | ✅ |
|  | Approve actions in the app | ✅† | ✅ | ✅ |
|  | Queue or steer while running | ✅† | ✅ | ✅ |
|  | Resume past sessions | ✅† | ✅ | ✅ |
|  | Attach images | ✅† | ✅ | ✅ |
|  | Rewind to an earlier turn | ✅† | ✅ | ✅ |
|  | Choose model per session | ✅† | ✅ | ✅ |
|  | Review the agent's changes | ✅† | ✅ | ◐ |
|  | Follow from a phone or browser | ❌ | ✅ | ? |
| **Terminal** | Survives an app restart | ◐ | ◐ | ◐ |
|  | Browser pane | ✅ | ✅ | ? |
| **Code intelligence** | Call graph or impact queries | ◐ | ✅ | ✅ |
|  | Search the repository | ✅ | ✅ | ✅ |
|  | Edit files | ✅ | ✅ | ✅ |
|  | Serves its data over MCP | ✅ | ? | ? |
| **Accessibility and keyboard** | Screen reader support | ◐† | ✅ | ✅ |
|  | Rebind shortcuts | ◐† | ✅ | ✅ |
| **Platforms and moving in** | macOS | ◐ | ✅ | ✅ |
|  | Windows | ❌ | ✅ | ✅ |
|  | Linux | ❌ | ✅ | ✅ |
|  | Settings sync | ◐† | ✅ | ? |
|  | Import from other tools | ✅† | ✅ | ✅ |
| **Pricing, licensing and privacy** | Usable at no cost | ✅ | ✅ | ✅ |
|  | Works without an account | ✅ | ✅ | ✅ |
|  | Open source | ✅ | ◐ | ✅ |
|  | Telemetry off by default or can be turned off | ✅ | ◐ | ✅ |
<!-- END GENERATED: parity-editors -->

### Additional 2026 ADEs & Specialists Checked (`2026-11-27`)

- **Worktrunk (`max-sixty/worktrunk`):** Rust CLI that **already uses APFS `clonefile`/CoW** for worktree dependency caches (`node_modules`, `target/`), lifecycle hooks, and port allocation. Waylode's differentiation is combining CoW caches with a desktop ADE, `StackedStore` DevMap graphs, a host-load governor, and an AIMD pure-ODB batch lander (CLI on `main`).
- **Windsurf 2.0 / Devin Desktop (Cognition):** Parallel Cascade worktrees + MCP client (Devin Desktop can run any ACP agent); an AST blast radius with affected tests, a cross-vendor peer bus, a host-load governor and an ODB merge train were **not found** in the pages read.
- **Google Antigravity:** `invoke_subagent` (Boost, Swarm and Teamwork modes), messaging among its own agents, subagent worktrees, integrated browser, and semantic indexing; a cross-vendor local peer bus of its own (Antigravity sessions can join Waylode's), a Git GUI or merge train, CoW caches and a host-load governor were **not found** in the pages read.
- **Kiro:** Spec-driven waves (`tasks.md`), Kiro Crew, Tree-sitter + LSP, and `PreToolUse` hooks; a full Git GUI, cross-vendor peer mailbox, ODB merge train and host-load governor were **not found** in the pages read.
- **Sourcegraph Amp:** a local CLI plus a cloud Orb per thread, agent-to-agent messaging among Amp threads (agents can start and message other Amp agents and move files between them), and shareable team threads; it is not a local Rust Git/load control plane.
- **OpenCode / Paradev / Claude Squad / GitButler:** OpenCode (200+ providers, LSP, `opencode.jsonc` permissions), Paradev (formerly Superset; Electron orchestrator for parallel CLI agents in worktrees), Claude Squad (`git worktree` + `tmux`), and GitButler (virtual/stacked branches in one checkout; agents drive it via the `but` CLI) each solve slices of parallel coding, without combining an AST code graph, 3-layer collision radar, A2A peer bus, host-load governor, and ODB batch lander (not found in the pages read).
- **Added `2026-11-28` (see the [Whale field guide](launch/WHALE_FIELD_GUIDE.md) for the full tables):**
  - **MCP Agent Mail:** a cross-vendor mailbox (Claude Code, Codex CLI, Gemini CLI, Copilot CLI) with advisory path-glob file reservations and a commit hook. It matches file paths only, not the call graph.
  - **codebase-memory-mcp:** a local open-source MCP server that maps uncommitted changes to blast radius. Its affected-test selection is experimental and limited to supported C/C++ harnesses, and it indexes linked worktrees as separate projects.
  - **CodeGraph:** a local open-source MCP server with impact analysis (a blast-radius summary in the default `explore` tool) and a CLI `codegraph affected` for tests. It warns when a worktree silently borrows the main checkout's index rather than sharing one by design.
  - **Vibe Kanban:** its MCP server gives agents issue tools, but they only work when it is connected to a self-hosted Vibe Kanban cloud. Its maker, bloop, shut down on `2026-04-10`, and the project is community-maintained.
  - **Beads:** an issue tracker built for agents.
  - **GitHub merge queue, Graphite, Mergify:** hosted merge queues that batch PRs after push.
  - **GitKraken Kepler:** GitKraken's own agent workspace, with parallel agents across repositories and a kanban board. It is a separate product from GitKraken Desktop, and its features are not credited to Desktop in the table above (checked from search summaries, not read in full).
  - **A2A protocol:** the Linux Foundation protocol for agent-to-agent delegation. Waylode's A2A Peer Bus is a local feature and does not implement it.

### What the November check found

- Waylode is not the only app with agent guards (Zed, GitKraken, Claude Code, Kiro), with worktree agents (Zed, GitKraken, Cursor, VS Code, Claude Code, Windsurf, Worktrunk), or with an MCP server (T3 Code and Conductor; for GitKraken and Claude Code it comes with the command-line tool, not the desktop app). Conductor also has cross-vendor agent chats, an iOS app and a cloud, Warp has parent and child agent messaging, VS Code agents can send follow-up messages to other sessions, and Cursor Projects has a coordinator with a shared board.
- No product we checked, including the `2026-11-28` additions, showed these: collision warnings that check the call graph, one code index shared across worktrees with uncommitted edits layered on top, local pre-push batch landing of agent branches, documented load-based admission with a human override before an agent starts, and a built-in `done` gate on passed verification. That means "not found in the products we checked", not "no other product has it".
- The case for Waylode is all of it in one native app, alongside a full Git client and a pure-ODB batch lander (Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main`).

## Drawbacks, for each product, for multi-agent work

Each line names a limit the product's own documentation states. None is an opinion.

| Product | Drawback for running many agents across many repos | Source |
|---|---|---|
| Claude Code | Claude only; Agent View lists its background sessions and `/list-agents` its live sessions (not bare mode); Agent Teams coordination stays within Claude | code.claude.com/docs/en/agent-view, /cross-session-messaging, /agent-teams |
| T3 Code | Electron app; threads rather than a Kanban board (Labs workflows exist); no documented admission control found | github.com/pingdotgg/t3code, mintlify.com/pingdotgg/t3code |
| VS Code | Codex in the Agents window needs the experimental Agent Host (extension-based Codex runs in the Chat view); docs call a worktree "not a security boundary"; no MCP server mode found | code.visualstudio.com/docs/agents/concepts/agent-harnesses |
| Cursor | Cloud environments span up to 300 repos; no MCP server mode found | cursor.com/docs/configuration/worktrees, cursor.com/changelog |
| Conductor | Announced it is joining Meta, then withdrew its shutdown notice (v0.94.2, `2026-11-13`); PostHog analytics; multi-repo workspaces are experimental; warns agents in one workspace can edit the same files | conductor.build/changelog, conductor.build/docs/concepts/parallel-agents (same-file warning) |
| Codex app | OpenAI agents only; MCP client only (`codex mcp-server` removed); threads capped by `agents.max_concurrent_threads_per_session` | openai.com/index/introducing-the-codex-app, developers.openai.com/codex, learn.chatgpt.com/docs/changelog |
| Zed | An editor with a Git Graph; creating a pull request opens the host's page, and reviewing one, its checks and merging it are **?** in the [matrix](parity/MATRIX.md#zed) (not found in the pages read); hosted AI and collaboration send server-side data | zed.dev/docs/git, /telemetry |
| Warp | A terminal; a Code Review panel but no commit graph found; telemetry opt-out | docs.warp.dev/agents/, /platform/harnesses/ |
| GitKraken | Electron; Conflict Prevention warns about overlap with the target branch or teammates' commits, and a warning between two agents' worktrees was not found | help.gitkraken.com/gitkraken-desktop/ |
| Tower | No agent launching, task board or guards found; no GitHub Actions UI | git-tower.com/features/all-features |

**Coming from Conductor?** See the [Conductor migration guide](launch/MIGRATING_FROM_CONDUCTOR.md) for a 1:1 concept map, what Waylode adds, and honest platform/release limits.

**Waylode's own limits.** It is hand-tested on macOS only (beta.1 was macOS only; beta.2, not yet published, adds Windows and Linux installers that nobody has hand-tested). It has no cloud agents, and beta.1 has no remote execution; on `main`, Manvi chat (Claude Code conversations and, once turned on in Settings, Codex and custom ACP agents) can run on your own SSH hosts, but there is no remote approval in this build (`wayloded --relay` exits with an error). It is not a full code editor; it has basic edit and save in the file viewer. The `PreToolUse` command gate, the edit hook and Signal Guard cover Claude Code, and other agents only in part: Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes), the Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did; Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin; Grok gets none. Git writes made through Waylode's own MCP tools pass the same gate for any MCP client, and Manvi-managed runs (Claude Code, Codex, Antigravity) ask you to approve actions in the app unless you pick a preapproved permission mode. In Claude Code's `bypassPermissions` mode the command gate, the collision ask and Signal Guard report what they would have refused instead of enforcing it; only the host-load refusal and `enforce`-mode claims still deny. Messages reach a session without polling only for Claude Code and Antigravity sessions Waylode launched. The Land Queue does not verify each branch of a batch, and `verify_in_scratch` is on by default in MCP and cannot be turned off for a protected branch. Worktrees are not an OS sandbox. Conductor now has cross-vendor agent chats, an MCP server, an iOS app and a cloud, so those are no longer gaps on its side.

### Free and open source

- **Waylode Primary (Free & Open Source, `MIT OR Apache-2.0`):** Zero sign-in and zero local paywalls across the desktop ADE, local DevCouncil engines (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, public OSS PR Gate), local Manvi harness/policy enforcement and an Anthropic spend cap (`manvi budget`), and **BYOK** compute (your own model keys and your own machines; beta.1 has no remote execution, and on `main` Manvi chat can run on your SSH hosts).

## Where the others are stronger

- **MCP Agent Mail** is a focused mail and reservation server any MCP agent can use, with its own TUI and web UI (MIT licence with a rider restricting use by OpenAI and Anthropic).
- **codebase-memory-mcp and CodeGraph** give any MCP agent a local code graph with impact analysis, without installing a desktop app.
- **Worktrunk** is a focused Rust CLI that already does APFS `clonefile`/CoW dependency caches, lifecycle hooks, and port allocation cleanly in the terminal.
- **Zed** is a full editor with its own agent, edit prediction and real-time multiplayer.
- **Warp** has managed cloud agents (Oz), scheduled or triggered automation, and parent and child agent messaging that includes third-party agents.
- **GitKraken** has a mature git GUI, issue-tracker integration (Launchpad, Jira, Trello) and team and enterprise plans. Waylode imports GitHub issues as tasks, and on `main` (not in beta.1) also Linear and Jira issues, one way, so this stays a GitKraken strength.
- **Conductor** has an MCP server (v0.82.0), cross-vendor agent chats (v0.95.0), a cloud, an iOS app (with remote control of the Mac, v0.92.0), routines (scheduled or triggered by a GitHub Action, v0.85.0), auto-resume when Claude Code or Codex hits a usage limit (v0.99.0) and a status-grouped workspace sidebar, which Waylode does not match on mobile, cloud or scheduling.
- **Tower** is a long-polished git client with a PR manager across eight hosting services (Tower 18.5, 2026-11-25, added Gitea, Forgejo and Codeberg).
- **Claude Code and Codex** are the agents themselves. They have first-party depth and cloud sessions. Claude Code has cloud routines that run with the laptop shut; Codex has cloud tasks and local automations (the automations need the machine awake).
- **VS Code and Cursor** are editors: in-place editing, debugging and extensions. Cursor adds best-of-N and cloud VMs.
- **T3 Code** supports the most agent vendors and also runs on mobile and web.
- **Cloud products** win on always-on execution, shared sessions and team admin.

## Sources (Verified `2026-11-27`)

- **Claude Code:** [worktrees](https://code.claude.com/docs/en/worktrees), [agent teams](https://code.claude.com/docs/en/agent-teams), [mcp](https://code.claude.com/docs/en/mcp), [monitoring usage](https://code.claude.com/docs/en/monitoring-usage), [data usage](https://code.claude.com/docs/en/data-usage), [agent view](https://code.claude.com/docs/en/agent-view), [desktop](https://code.claude.com/docs/en/desktop)
- **T3 Code:** [GitHub](https://github.com/pingdotgg/t3code) (`apps/desktop/package.json` pins Electron; `docs/user/source-control.md` for PRs and CI checks; `terminal.md` and `background-service.md` for scrollback and Linux priority), [desktop guide](https://www.mintlify.com/pingdotgg/t3code/guides/desktop-app)
- **VS Code:** [agents overview](https://code.visualstudio.com/docs/copilot/agents/overview), [worktrees](https://code.visualstudio.com/docs/copilot/agents/worktrees), [mcp servers](https://code.visualstudio.com/docs/copilot/agent-customization/mcp-servers), [monitoring agents](https://code.visualstudio.com/docs/copilot/agents/guides/monitoring-agents), [telemetry](https://code.visualstudio.com/docs/configure/telemetry), [workspace context](https://code.visualstudio.com/docs/copilot/reference/workspace-context) (`#usages`), [agent harnesses](https://code.visualstudio.com/docs/agents/concepts/agent-harnesses) (Agent Host and the Chat view); Electron per the microsoft/vscode `package.json`
- **Cursor:** [agent](https://cursor.com/docs/agent), [worktrees](https://cursor.com/docs/configuration/worktrees), [mcp](https://cursor.com/docs/context/mcp), [opentelemetry export](https://cursor.com/docs/enterprise/opentelemetry-export), [cloud agents](https://cursor.com/help/ai-features/cloud-agents), [changelog](https://cursor.com/changelog) (2026-10-16: cloud environments up to 300 repositories)
- **Electron checks (2026-11-28):** the Claude.app (6.6395.1), Cursor.app (3.30.14) and ChatGPT.app bundles on the author's Mac contain Electron frameworks or an `app.asar` (no published statement was found); T3 Code, VS Code and GitKraken come from the sources above, and Conductor from its v0.95.0 changelog entry.
- **Conductor:** [announcement](https://www.conductor.build/announcement), [changelog](https://www.conductor.build/changelog) (v0.78.0 cloud; v0.82.0 Conductor MCP, 2026-08-20; v0.90.0 iOS app; v0.94.2 cloud not shutting down; v0.95.0, 2026-11-16: Electron instead of Tauri, cross-vendor agent chats, status-grouped sidebar; v0.96.0 memory-pressure fix; v0.101.0 experimental multi-repo workspaces)
- **Codex app:** [introducing the codex app](https://openai.com/index/introducing-the-codex-app), [codex docs](https://developers.openai.com/codex), [codex cli](https://learn.chatgpt.com/codex/cli), [Codex changelog](https://learn.chatgpt.com/docs/changelog) (Linux preview 2026-08-11, multi-folder projects 2026-07-30, `codex mcp-server` removed 2026-09-05), [subagents](https://learn.chatgpt.com/docs/agent-configuration/subagents) (`agents.max_concurrent_threads_per_session`)
- **Zed:** [external agents](https://zed.dev/docs/ai/external-agents), [parallel agents](https://zed.dev/docs/ai/parallel-agents), [tool permissions](https://zed.dev/docs/ai/tool-permissions), [git](https://zed.dev/docs/git), [telemetry](https://zed.dev/docs/telemetry)
- **Warp:** [download](https://www.warp.dev/download), [agents](https://docs.warp.dev/agents/), [harnesses](https://docs.warp.dev/platform/harnesses/), [Code Review panel](https://docs.warp.dev/_llms-txt/code.txt), [agent notifications for CLI agents](https://docs.warp.dev/_llms-txt/agents.txt)
- **GitKraken:** [agents](https://help.gitkraken.com/gitkraken-desktop/agents/), [worktrees](https://help.gitkraken.com/gitkraken-desktop/worktrees/), [GitHub Actions](https://help.gitkraken.com/gitkraken-desktop/github-actions/), [terminal](https://help.gitkraken.com/gitkraken-desktop/terminal/), [MCP tools (22, official reference)](https://help.gitkraken.com/mcp/MCP-tools-reference/), [CLI security](https://help.gitkraken.com/gitkraken-cli/gk-cli-security/), [Electron blog](https://gitkraken.com/blog/5-electron-apps)
- **Tower:** [features](https://www.git-tower.com/features/all-features), [worktrees](https://www.git-tower.com/features/worktrees), [worktrees mac](https://www.git-tower.com/help/guides/worktrees/overview/mac), [PRs](https://www.git-tower.com/help/guides/pull-requests/working-with-pull-requests/windows), [CLI mac](https://www.git-tower.com/help/guides/integration/cli-tool/mac), [privacy](https://www.git-tower.com/legal/privacy-policy)
- **2026 Specialists:** [Worktrunk](https://github.com/max-sixty/worktrunk) ([worktrunk.dev](https://worktrunk.dev)), [Windsurf](https://windsurf.com/blog) (Windsurf 2.0 / Devin Desktop), [Antigravity](https://antigravity.google/docs) ([subagents](https://antigravity.google/docs/subagents)), [Kiro](https://kiro.dev/docs), [Sourcegraph Amp](https://ampcode.com), [OpenCode](https://opencode.ai/docs) ([permissions](https://opencode.ai/docs/permissions/); 200+ providers per its homepage), [Paradev](https://github.com/ParadevAI/Paradev) (`apps/desktop/package.json` pins Electron), [Claude Squad](https://github.com/smtg-ai/claude-squad), [GitButler](https://gitbutler.com) ([AI agents overview](https://docs.gitbutler.com/ai-agents/overview))

**Added or corrected on `2026-11-28`:**

- **Antigravity:** [hooks](https://antigravity.google/docs/hooks) (Antigravity supports a `PreToolUse` hook that can deny a tool call; Waylode's Antigravity plugin registers none)
- **Cursor:** [Projects](https://cursor.com/docs/agent/projects) (coordinator, shared task list and board, coordinator-to-coordinator messaging; 3.26.13+)
- **Zed:** [1.28.1 release notes](https://zed.dev/releases/stable/1.28.1) (Git Graph "Refs" column, 2026-11-11; the graph itself is older)
- **Warp:** [multi-agent runs](https://docs.warp.dev/agent-platform/cloud-agents/orchestration/multi-agent-runs/), [2026 changelog](https://docs.warp.dev/changelog/2026/) (third-party agents can wait for messages, 2026.11.19), [agent profiles and permissions](https://docs.warp.dev/agents/capabilities/agent-profiles-permissions/)
- **Conductor:** [parallel agents](https://conductor.build/docs/concepts/parallel-agents) (same-file warning), [changelog](https://www.conductor.build/changelog) (v0.85.0 routines, v0.92.0 iOS remote control, v0.96.0 memory-pressure fix note, v0.99.0 auto-resume)
- **Claude Code:** [cross-session messaging](https://code.claude.com/docs/en/cross-session-messaging) (`/list-agents`), [routines](https://code.claude.com/docs/en/routines)
- **Codex:** [changelog](https://learn.chatgpt.com/docs/changelog) (CLI agent mailbox, 0.171.0 on 2026-11-20), [Codex automations](https://openai.com/academy/codex-automations) (seen only in search summaries)
- **T3 Code:** [subagents and workflows docs](https://github.com/pingdotgg/t3code) (`docs/user/subagents.md`, `docs/user/workflows.md`)
- **Amp:** [manual](https://ampcode.com/manual), [agent-to-agent](https://ampcode.com/docs/orbs/agent-to-agent)
- **Tower:** [release notes](https://www.git-tower.com/release-notes) (18.5, 2026-11-25)
- **VS Code:** [Agents window](https://code.visualstudio.com/docs/agents/run/agents-window.md) (no multi-root sessions yet)
- **Vibe Kanban:** [MCP server integration](https://vibekanban.com/docs/integrations/vibe-kanban-mcp-server) (issue tools need a self-hosted cloud), [shutdown notice](https://vibekanban.com/blog/shutdown)
- **CodeGraph:** [github.com/colbymchenry/codegraph](https://github.com/colbymchenry/codegraph) (default `explore` tool includes a blast-radius summary)
- **GitKraken Kepler:** [gitkraken.com/kepler](https://gitkraken.com/kepler)

**Caveats.** These sources back the text of this page; the tables' sources are in the [matrix](parity/MATRIX.md#evidence). Changelog-derived statements (Conductor, Codex) reflect releases up to `2026-11-25` and can change quickly; a Conductor memory-pressure check is inferred from a fix note, not documented as a feature. Kepler is a separate GitKraken product, and its features are not credited to Desktop.
