# Waylode

<p align="center">
  <a href="https://waylode.vbcr.dev/"><img src="https://img.shields.io/badge/website-waylode.vbcr.dev-38BDF8?style=flat&logo=safari&logoColor=white" alt="Website"></a>
  <a href="https://github.com/bharathvbcr/GitPulse/actions/workflows/ci.yml"><img src="https://github.com/bharathvbcr/GitPulse/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/bharathvbcr/GitPulse/actions/workflows/coverage.yml"><img src="https://github.com/bharathvbcr/GitPulse/actions/workflows/coverage.yml/badge.svg" alt="Coverage"></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/bharathvbcr/GitPulse"><img src="https://api.scorecard.dev/projects/github.com/bharathvbcr/GitPulse/badge" alt="OpenSSF Scorecard"></a>
  <a href="https://github.com/bharathvbcr/GitPulse/releases"><img src="https://img.shields.io/github/v/release/bharathvbcr/GitPulse?include_prereleases&sort=semver" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
  <img src="https://img.shields.io/badge/tested%20on-macOS-lightgrey" alt="Tested on macOS; beta.2 Windows and Linux installers are CI-built, with one scripted Windows 11 x64 run">
  <img src="https://img.shields.io/badge/built%20with-Tauri%202%20%7C%20Rust%20%7C%20Svelte%205-orange" alt="Tech Stack">
</p>

<p align="center"><sub>Tested on macOS. beta.2 is the first beta with Windows and Linux installers; they are built and covered by CI, Windows has had one scripted run on Windows 11 x64 (not on Arm, MSI not installed, no one walked the UI), Linux has had none by hand, and the Windows installers are not code-signed.</sub></p>

**A workspace, not a chat window. Waylode (also called "Whale") is the local-first command centre for agentic coding.**

Waylode is built for the agentic era. It gives the same information and the same tools to the
people and to the agents doing the work. It launches Claude Code, Codex, Manvi, Grok and Antigravity side by side
across all your repositories. An agent can get its own worktree (a task attempt when you choose one or the checkout is busy, the dock's **Isolated Worktree Agent Split…**, or Claude Code's own worktrees through Waylode's hook) with a stacked code map built by the separately installed `devmap` CLI; Claude Code
agents also get Manvi's command gate and the collision hook. A host-load scheduler keeps the machine responsive. A full Git client sits in the same window. It is a
native Rust and Tauri 2 app with a Svelte 5 frontend, free and dual-licensed under `MIT OR Apache-2.0`.

<!-- BEGIN GENERATED: gitpulse-readme-download-link -->
[Download v0.2.0-beta.1](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) ·
<!-- END GENERATED: gitpulse-readme-download-link -->
[Getting started](docs/GETTING_STARTED.md) ·
[Onboarding & permissions](docs/ONBOARDING.md) ·
[Why Waylode](docs/WHY_WAYLODE.md) ·
[Agents guide](docs/AGENTS_GUIDE.md) ·
[Documentation](docs/README.md) ·
[Website](https://waylode.vbcr.dev/) ·
[Release notes](CHANGELOG.md) ·
[0.2.0 notes](docs/RELEASE_NOTES_v0.2.0.md)

![Waylode on macOS: a Claude Code agent fixing two wiki pages in a worktree, with Follow agent showing each file it edits beside its terminal](docs/assets/hero-agents.webp)

## What sets Waylode apart

Across the agentic workspaces, editors, terminals, Git clients, code-index tools and coordination tools we checked against official documentation and public repositories on `2026-11-27` and `2026-11-28`, none combined all six of these capabilities in one local-first native app (details and sources in [Why Waylode](docs/WHY_WAYLODE.md) and the [Whale field guide](docs/launch/WHALE_FIELD_GUIDE.md)). "Not found" below means not found in the pages we read, not that no product has it:

| Differentiating Capability | Outcome & Shipped Mechanism | Typical ADE Gap (as of `2026-11-28`) |
| --- | --- | --- |
| **1. Code Index Integration (*Whale Sonic* · DevMap)** *(`StackedStore` in beta.1 and on `main`)* | **Any agent that asks sees what an edit breaks before writing.** DevMap `StackedStore`, read in-process (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy Tree-sitter `delta.sqlite` overlays across the worktrees Waylode creates for agents); building the index and the overlays needs the separately installed `devmap` CLI, and without it these features are unavailable. Layered blast radius that flags unattributed calls instead of hiding them, backward regression suspects, confidence-tiered dead symbols (`0.9` act-on vs `0.4` unconfirmed), and affected tests with scoped `CI:local`. | None of the major ADEs we checked (Cursor, Windsurf, Copilot, Claude Code, Kiro, JetBrains, Sourcegraph) documents blast radius plus affected tests for its agents; they rely on embeddings, grep, or single-symbol LSP lookups. Open-source MCP servers (codebase-memory-mcp, CodeGraph) do offer it. One shared index with each worktree's changes layered on top was **not found**. |
| **2. Cross-Vendor A2A & 3-Layer Collision Radar (*Whale Song* & *Whale Pod*)** | **Stop parallel agents from colliding—across vendors.** Live discovery of unlaunched `claude`, `codex`, `antigravity`, `devcouncil`, and `manvi` sessions; a peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_*`; messages arrive live in Claude Code and Antigravity sessions Waylode launched; Codex and Cursor sessions get them at hook boundaries (`peer-inbox`, on `main`)), structured asks (`waylode_inbox_*`, any MCP client), worktree lane bus, **Send to agent** (a live Claude Code or Antigravity session, or a Manvi managed run), and a 3-layer CSR/ODB collision radar — enforceable locally and in CI via opt-in CLI exit codes (`waylode-worktree radar --fail-on claim,semantic,odb|all --branch <name> --fail-on-incomplete` and `waylode-worktree claim --fail-on-conflict`, exiting `10` on collisions and `3` on incomplete scans, with exit `0` preserved by default), a `.githooks/pre-push` branch gate (invoking `waylode-worktree radar --fail-on odb,claim` with `WAYLODE_SKIP_RADAR_HOOK=1` and `--no-verify` bypasses), file/symbol claims for Claude Code edits (`shared_checkout_guard` for shared checkouts and `cross_worktree_claim_guard` for sibling worktrees: `ask` by default, `enforce` denies fresh live claims even in `bypassPermissions` while failing open to `ask` on degraded/unreadable/unknown-owner state, `off` is advisory), a Claude Code `PreToolUse` hook that asks before an edit to a file another worktree has uncommitted changes to (informing only when DevMap shows disjoint symbols or a stale index), and an opt-in `waylode-worktree radar --publish`, which puts the radar's verdict over your worktrees on a commit as the `waylode/collision-radar` Check Run or Commit Status through `gh api`, without hosted Waylode servers. | MCP Agent Mail offers cross-vendor messaging and path-glob file reservations; Claude Code messages only Claude Code sessions; others isolate by branch/worktree or warn only in docs. A collision warning that checks the call graph, not just file paths, was **not found**. |
| **3. Pure-ODB Merge Train & `git replay` Stack Restacking** *(on `main`, not in beta.1)* | **Land several agent branches in one atomic update without thrashing your working tree.** AIMD batched Land Queue (`cmd_worktree_merge_batch`, the `waylode-worktree land-batch` CLI, and the `waylode_worktree_merge_batch` MCP tool via `ObjectQuarantine` `git merge-tree --stdin`; the Worktrees panel has a button for it, and `verify_in_scratch` is on by default in MCP and cannot be turned off for a protected branch), `git replay` branch stack restacking from the Work view's stack viewer (needs Git 2.53; linked worktrees have to be clean), and a CLI/MCP tool (`waylode_land_proposals`) that lists and sweeps conflict proposals under `refs/gitpulse/proposals/` (no shipped path creates one yet). | Hosted merge queues (GitHub, Graphite, Mergify) batch PRs on the server after push. Local, pre-push batch landing of agent worktrees was **not found** in the agent workspaces we checked. |
| **4. Load & Agent Scheduler (Host-Load Governor & APFS CoW Worktrees)** | **Run many agents without melting your Mac.** Launch admission (an agent launch is refused, not queued, on memory pressure, swap, compressor or low disk by default, with a human-only **Admit anyway** that lasts two minutes, after a system dialog; heavy cargo/go builds queue for slots), build slot leases & queue (with queue position on the terminal pill; in sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix), one-click parking of idle Claude Code and Antigravity sessions Waylode launched, macOS `PRIO_DARWIN_PROCESS` background QoS isolation + shared git spawn gate, live CPU/GPU/memory/thermal/storage host-load strip, and APFS `clonefile` dependency caches (one cloned `target` held `1.8 MB` of private bytes out of `66 GB` logical vs `26.7 GB` cold build on Waylode's repo; single manual observation on 2026-11-14, not an automated benchmark baseline). | Claude Code stops idle sessions once memory stays low (after the fact); Codex and Jules cap thread counts. Documented admission control with a human override was **not found** (Conductor's 0.96.0 notes show it gates starting subagents and new chats on memory pressure). `worktrunk` ships APFS `clonefile` CoW caches in a focused Rust CLI without a desktop ADE, load governor, `StackedStore`, or ODB merge train. |
| **5. Verification-Gated, Agent-Writable Task Board** | **Follow-up bugs become verified cards, not lost scroll-back.** Five-column cross-repo & saved-workspace Kanban board (up to 2,000 cards shared per fill), one-click agent launch from cards, `waylode_add_task` with duplicate gating + `expected_revision` concurrency protection, `waylode_import_tasks` (Markdown briefs) and `waylode_merge_tasks` (fold duplicates), and `waylode_complete_task` requiring passed Manvi verification on the worktree's current `HEAD` before moving to `Done`. | Agents can file tasks elsewhere (Vibe Kanban's MCP server issue tools, which need a self-hosted Vibe Kanban cloud; Beads). `done` held until verification passes on the current `HEAD`, built in rather than a hook you write yourself (Claude Code's `TaskCompleted`), was **not found**. |
| **6. Manvi Guards, Provenance & Full Native Git GUI in Rust/Tauri 2** *(Mavi threads on `main`, not in beta.1)* | **Policy gates, undo snapshots, and a full Git GUI in one native window.** Manvi's command gate (eight statuses in Waylode) (Claude Code `PreToolUse`), `HostScope` checkout fences, person-granted `.git` path/inode/birth-time trust, `dc-redact` secret gate on commits and pushes Waylode makes, CAS pre-op undo (`refs/gitpulse/ops/`; for Claude Code's gated git commands and Waylode's own UI git operations, macOS, best effort), opt-in Turn Checkpoints on macOS (`refs/gitpulse/turns/`; Claude Code at turn start and end, Antigravity at turn end; toggle under **Settings → Agents → Agent safety and checkpoints** or in the Turn checkpoints panel, with guarded **Restore** and `waylode_checkpoint_restore`), WAL provenance ledger, persistent `waylode-ptyd` + localhost Browser pane, Mavi structured threads (Claude Code only; `main`), and a lane-solved Git GUI (`34.51 ms` linear / `22.94 ms` merge-heavy lane solve and `57.94 ms` window assembly on 100k synthetic commits; git walk, `28.20 ms` serialize, and `137.45 ms` decode are separate — see [docs/PERFORMANCE.md](docs/PERFORMANCE.md)). | Most ADEs are Electron chat/editor shells without a full Git graph/reflog, CAS pre-op undo, WAL provenance, or a deterministic command gate (eight statuses); native Git GUIs lack agent A2A, code graphs, and load governors. |

## Why Waylode

Most agent apps are organised around a chat transcript: one agent, one conversation, and you scroll
to find out what happened. Waylode is organised around the work itself: repositories, worktrees,
tasks, sessions, code and machine load. It shows that state to you in the UI, and to your agents
through the same facts over MCP (105 tools: 92 `waylode_*` and 13 `devmap_*`, plus 4 prompts and 12 resources: 10 facets, a manifest and a health document). Git-backed read tools work in any MCP client for repositories you have trusted, or whose own Git setup runs nothing (the task board still needs trust; see [Security](docs/SECURITY.md); beta.1 answers only repositories you trusted in the desktop app); the MCP binary ships inside the app.

When you run several agents across several repositories, these are the problems Waylode is built for:

- **You lose the map (*Whale Pod* · Fleet & Agents Tree).** Live session detection finds agent sessions across your repositories, including ones Waylode did not launch (`claude`, `codex`, `antigravity`, `devcouncil`, `manvi`), and the agent tree nests them alongside Fleet (`⌘⇧F`).
- **Agents collide (*Whale Song* · A2A Peer Bus & 3-Layer Radar).** The 3-layer CSR/ODB collision radar (run on demand), file claims (Claude Code edits, `main`), and the Claude Code `PreToolUse` collision hook warn before two agents' edits meet. Agents coordinate through a peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_*`; live delivery to Claude Code and Antigravity sessions Waylode launched; Codex and Cursor sessions get messages at hook boundaries on `main`), structured asks (`waylode_inbox_*`, any MCP client), worktree lane messages, and **Send to agent** (a live Claude Code or Antigravity session, or a Manvi managed run).
- **Agents do damage.** Manvi's command gate (eight statuses in Waylode) (Claude Code only; Waylode's Antigravity plugin registers no `PreToolUse` hook, since Antigravity supports one but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes; the Codex plugin names Waylode's shared hooks file (on `main`), which delivers peer messages (`peer-inbox`)), person-granted inode-bound repository trust, the `dc-redact` secret gate on commits and pushes Waylode makes (not an agent's own raw `git commit`), Signal Guard (refuses Claude Code agents' `pkill`/`killall` pattern kills that would reach Waylode or an agent session), and CAS pre-operation undo snapshots (`refs/gitpulse/ops/`; Claude Code's gated git commands and Waylode's own UI git operations, macOS, best effort) limit what an agent can do. In Claude Code's `bypassPermissions` mode the gate, the collision ask and Signal Guard report what they would have refused instead of enforcing it; only the host-load refusal and `enforce`-mode claims still deny.
- **Agents do not know the code (*Whale Sonic* · DevMap Code Graph).** Read in-process via `StackedStore` (`stack_lease.json` + sealed `base.sqlite` + lazy Tree-sitter `delta.sqlite` overlays, built by the separately installed `devmap` CLI; without it these features are unavailable), DevMap gives you and them layered blast radius that flags unattributed calls, backward regression suspects, confidence-tiered dead symbols (`0.9` vs `0.4`), and affected tests with scoped `CI:local`.
- **The laptop melts.** The Host-Load Governor refuses (does not queue) an agent launch on memory pressure, swap, compressor or low disk by default, with a human-only **Admit anyway** (two minutes, after a system dialog); heavy cargo/go builds queue for slots. It also issues build slot leases (sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix), parks idle Claude Code and Antigravity sessions Waylode launched, and isolates background spawns under macOS QoS. On `main`, pressure relief goes further (see below).
- **You still need Git.** The commit graph, `git replay` branch stack tree, diffs, 3-way conflicts, the Land Queue (CLI on `main`), turn checkpoints, reflog, pull requests, and Actions are in the same window.

The task board is part of this. An agent that finds out-of-scope work files it with `waylode_add_task`,
and it lands on your board instead of scrolling away in a transcript. You can launch an agent from any
card.

Waylode does not replace Claude Code, Codex, Antigravity, Grok, Manvi or your editor. It launches, watches, guards (where the vendor allows it) and lands their
work. [Waylode philosophy](docs/PHILOSOPHY.md) explains the design thesis ("a workspace, not a chat
window"), host-resource invariants, and deliberate boundaries with Manvi and DevCouncil; [Why Waylode](docs/WHY_WAYLODE.md) has the dated comparison with other tools, including where
they are stronger. The [agents guide](docs/AGENTS_GUIDE.md) covers running agents.

**Platforms.** Waylode is tested on macOS. beta.2 ships Windows and Linux installers for the first time; they are built and covered by CI; Windows has had one scripted run on Windows 11 x64 (see Install for what that did and did not cover), Linux has had none by hand. From beta.2, macOS installers are signed with a Developer ID and notarized by Apple; Windows installers are not code-signed yet, so SmartScreen warns. See [Install](docs/INSTALLATION.md).

- **Waylode Primary (Free & Open Source, `MIT OR Apache-2.0`):** Everything on your machine requires zero sign-in and has zero local paywalls, including the full desktop app, local DevCouncil engines (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, public OSS PR Gate), local Manvi harness and policy enforcement, and local MarkDev. beta.1 has no remote execution. From beta.2, Mavi (Claude Code conversations) can run on your SSH hosts, and on `main` an off-by-default, CLI-only (`wayloded --relay`) remote-approval relay exists for paid tiers. Bring-your-own-key runners are planned, not shipped.
- **Waylode Labs (Hosted Cloud & Team Collaboration — *in development & testing*):** Optional signed-in tiers (*Labs Geek*, *Labs Geek Squad*, *Enterprise*, served by the separate `gitpulse-relay` / `GitPulse-labs` stack) add **DevMap on Cloud** (R2 index cache and cross-repo team blast), **Team Collaboration** (Spaces, live team presence and cross-machine Space Radar, task sharing, Cloud A2A, team spend rollups, and team kill switch), **E2EE Device Sync & Mobile Steering**, and **Private PR Gates & Enterprise Governance** (org-signed policy bundles, SIEM/SOC 2 export, OIDC/SCIM, BYOC relay, MDM). Labs features are currently being built and tested, so rollout may take a while and plans or features may change. Primary stays offline unless you opt in, and E2EE capabilities remain fail-closed pending external crypto review. See [Waylode Labs](docs/LABS.md) and [Waylode Primary & Labs](docs/FEATURES.md#waylode-primary-free--waylode-labs).

## Waylode 0.2.0 (beta) and `main`

<!-- BEGIN GENERATED: gitpulse-readme-release-status -->
The latest published GitHub pre-release is [`v0.2.0-beta.1`](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) (macos only). `v0.2.0-beta.2` (adding macos, windows, linux installers) is not yet published on GitHub Releases; see [Releases](https://github.com/bharathvbcr/GitPulse/releases) for current downloads.
<!-- END GENERATED: gitpulse-readme-release-status -->
The first beta (`v0.2.0-beta.1`, macOS only) shipped under the pre-rename names (`GitPulse.app`, `gitpulse-mcp`, `gitpulse-hook`, `gitpulse_*` tools); beta.2 uses the Waylode names. `StackedStore` DevMap overlays shipped in the beta. `main` ahead of the beta adds `git replay` stack restacking, the Land Queue engine with its `waylode-worktree land-batch` CLI and `waylode_worktree_merge_batch` MCP tool, pressure relief, crash and reboot recovery, and Manvi System Steward; the Worktrees panel lands several branches with one button. Versions restart at 0.x because
only macOS is tested so far, and 1.0.0 is kept for the first release tested on all three systems.
Releases come on two channels: betas are tagged `vX.Y.Z-beta.N`, stable releases `vX.Y.Z`. See the
[0.2.0 release notes](docs/RELEASE_NOTES_v0.2.0.md) and [versioning](docs/INSTALLATION.md#versions-and-channels).
The [feature reference](docs/FEATURES.md) lists every area.

- **Agents (*Whale Song* & *Whale Pod*):** six launchers (Shell, Claude Code, Codex, Manvi, Grok, Antigravity) plus a Browser tab (macOS), live session detection (Claude Code, Codex, Antigravity CLI and IDE, DevCouncil, Manvi and Cursor sessions Waylode did not launch; not Grok), a collapsible agent tree, opt-in worktrees for agents (a task attempt when you choose one or the checkout is busy, the dock's **Isolated Worktree Agent Split…**, or Claude Code's own worktrees through Waylode's `WorktreeCreate` hook; a plain dock launch runs in the current checkout) with APFS copy-on-write dependency caches, a peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_register`, `_peers`, `_send`, `_inbox`, `_wait` with file-watch waits up to 45s; Claude Code and Antigravity sessions Waylode launched get messages live; Codex and Cursor sessions get them at hook boundaries (`peer-inbox`, on `main`) and can poll with `waylode_agent_inbox` / `waylode_agent_wait`), structured asks (`waylode_inbox_post`, `_read`, `_withdraw`), worktree lane messages, **Send to agent** (a live Claude Code or Antigravity session, or a Manvi managed run), 3-layer CSR/ODB collision radar, file claims with a Claude Code `PreToolUse` hook, and opt-in turn checkpoints on macOS (`refs/gitpulse/turns/`; Claude Code at turn start and end, Antigravity at turn end; off by default — toggle **Settings → Agents → Agent safety and checkpoints** or **Enable turn checkpoints** in the Turn checkpoints panel; capture and `waylode_turn_checkpoints` in beta.1, plus in-app list, diff, guarded **Restore** button with dirty-tree confirmation and pre-restore `refs/gitpulse/ops/` undo snapshot, and `waylode_checkpoint_restore` on `main`). The `waylode-mcp` server exposes 105 tools (92 `waylode_*`, with legacy `gitpulse_*` aliases accepted and `WAYLODE_MCP_EXPOSE_LEGACY=1` to advertise them, plus 13 `devmap_*`, or 92 with `WAYLODE_MCP_NO_DEVMAP=1`), 4 prompts (`waylode_preflight`, `waylode_collision_triage`, `waylode_handoff`, `waylode_session_brief`), and 12 `waylode://` resources (10 facets, a manifest and a health document).
- **Handoff and merge prediction (*Whale Song*):** `waylode_kickoff_agent` posts a handoff thread, registers file claims and moves the card to In progress (skipped when there is no board) for a `claude`, `agy` or `codex` lane; with its `spawn` argument it also starts the lane in a Waylode terminal (terminal orchestration is macOS only), and without `spawn` it starts no agent. `waylode_terminal_*` lets an agent run scoped child terminals inside the app. `waylode_merge_conflicts` works out whether each pair of worktrees on different commits would merge, up to every pair of 128 (git 2.38+), lists the pairs that conflict and counts the ones that do not, and `waylode_landed` reports whether and how a commit reached base (merge, fast-forward, squash, rebase). A task run is an attempt in its own worktree when you choose one or the checkout is busy: review it, merge the verified commit, or discard it.
- **Plugins and skills:** the Claude Code plugin ships MCP, skills and hooks; the Codex plugin ships MCP, skills and, on `main`, a hooks file that delivers peer messages; Waylode's Antigravity plugin delivers peer messages, session briefs and notifications and registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes), so Antigravity runs without Waylode's command gate and edit hook; Cursor gets a manifest plus, on `main`, a hooks file that delivers peer messages (`sessionStart`, `postToolUse`). Claude Code also gets `WorktreeCreate`/`WorktreeRemove` hooks (beta.1 and `main`, Claude Code only: copy-on-write caches, `.worktreeinclude`, a seeded DevMap store) and a load-gate hook that refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode). Twelve skills (a2a, collisions, commit-and-merge, insights, load, merge-prs, merge-train, parallel-tasks, tasks, terminal, worktrees, wrap-up); `merge-train` ships a Go `failset` tool that separates failures a batch introduced from ones main already had (nextest, vitest, `go test`, pytest, Playwright).
- **Pressure relief *(on `main`, not in beta.1; macOS-tested)*:** on sustained memory pressure it lowers the priority of running agent process trees; if pressure keeps rising it pauses (`SIGSTOP`) the heaviest build subtree of a Waylode-launched session in a trusted repository and resumes it when memory recovers. Health → Host load → Memory protection shows it and lets you pause, resume or end a tree.
- **Review gate *(beta.1 and `main`)*:** opt-in, off by default and turned on per repository, an agent attempt's commits cannot be merged or cherry-picked until a person records a review in the task's agent panel.
- **Crash and reboot recovery *(on `main`, not in beta.1)*:** an app-wide notice lists the agent sessions a crash or reboot cut off; **Reopen all** relaunches the Claude Code and Antigravity ones with resume, parents before children.
- **A task board agents write to:** five columns (Backlog, Ready, In progress, Review, Done), cross-repository and saved-workspace boards, up to 2,000 cards shared across a board's columns per fill, launch an agent from a card, and `waylode_add_task` with duplicate gating and `expected_revision` concurrency protection. `waylode_complete_task` marks a task done only after a passed verification; otherwise the card moves to Review.
- **Guards:** Manvi's command gate (Claude Code's `PreToolUse` only) classifies each decision into one of eight statuses (see [Security](docs/SECURITY.md)), repository trust is per repository (`.git` path, inode, and birth-time bound; only a person can grant it — the desktop on macOS, `waylode-mcp trust` on a headless Linux host, where it refuses inside a recognised agent session but an agent running as the same user could still get past that check; the MCP server never grants it), Signal Guard refuses Claude Code agents' `pkill`/`killall` pattern kills that would reach Waylode or an agent session, the `dc-redact` secret gate covers commits and pushes Waylode makes (not an agent's own raw `git commit`), and Claude Code's allowed git commands request a CAS pre-operation snapshot (`refs/gitpulse/ops/`) first (macOS, best effort: logged as unsnapshotted if it misses its deadline), as do Waylode's own UI git operations, with a checked undo.
- **Code intelligence (*Whale Sonic* · DevMap):** `StackedStore` worktree graph, read in-process (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy Tree-sitter `delta.sqlite` overlays; building them needs the separately installed `devmap` CLI, and without it these features are unavailable), layered blast radius that flags unattributed calls, affected tests with scoped `CI:local`, backward regression suspects, confidence-tiered dead symbols (`0.9` act-on for Go, Rust and TS/TSX only, `0.4` unconfirmed, and the cap for other languages), clones, `dcgrep` search, and symbol search (`:` / `::` queries, with `~` as a suffix on `::`) through the palette. Note that `waylode-mcp` is parser-free, so `devmap_preview` intentionally returns `available: false` and directs callers to `devmap preview` or the standalone `devmap mcp` server for unsaved-edit impact.
- **Load scheduler:** launch admission that refuses (rather than queues) on memory pressure, swap, compressor or low disk by default (with a human **Admit anyway** override), build leases with a queue for heavy builds, parking of idle Claude Code and Antigravity sessions Waylode launched, macOS `PRIO_DARWIN_PROCESS` background QoS isolation, a shared git spawn gate, and a host-load strip with CPU, GPU, memory, thermal and storage indicators.
- **Terminal:** nested splits (up to 8 panes), split groups, command blocks, a Browser pane for dev servers and websites (with shell-scoped port probing), terminal spawn flags (`model`, `mode`, `settings`) and hooked/screen permission prompt detection, and sessions that survive quitting the app on Unix (`waylode-ptyd`, protocol 5 on `main`, 4 in beta.1).
- **Five views on `main` (four in beta.1, no Mavi), 11 sections at HEAD:** Work (`Overview · Remote · Tasks`), Mavi (`main`; Claude Code conversations, inline approvals, `AskUserQuestion` cards, and live per-turn changes), Code (`Explorer · Map`), History (`Graph · Diff`) and Insights (`Pulse · Coverage · Health · Storage` with 13 Health sections), plus Fleet and an Agents plane.
- **Git client:** lane-solved commit graph with avatars, `git replay` branch stack tree with restack (needs Git 2.53), an AIMD batched Land Queue that lands several branches in one atomic update (`cmd_worktree_merge_batch`, `waylode-worktree land-batch`, and `waylode_worktree_merge_batch` MCP tool with `git merge-tree --stdin`; the Worktrees panel, CLI and MCP on `main`; `verify_in_scratch` is on by default in MCP and cannot be turned off for a protected branch), a CLI/MCP tool (`waylode_land_proposals`) that lists and sweeps conflict proposals (`refs/gitpulse/proposals/`; no shipped path creates one yet), hunk and line staging, a 3-way conflict editor, HEAD moves (reflog) with undo, WAL event ledger + provenance, and GitHub pull requests, issues, Actions and releases.
- **Customization (at the heart of Waylode, with more coming soon):** workspace modes on `main` (**Full Agentic**, **Pure Git** [Git client mode], and **Minimal**), **Zen mode**, `full`/`minimal`/`hidden` status bar, **Views** & **Features** toggles, declarative **Mods** (`waylode-mod/1`), custom keybindings, portable `waylode-profile/1` profiles, 21 theme presets on `main` (17 in beta.1; including Cobalt Way-Arc brand presets *Waylode Cobalt*, *Waylode Lodestar*, *VBCR Oxblood*, and *Waylode Gilded*), a My themes shelf (24), 11 built-in wallpapers plus your own image, Cobalt Way-Arc logo styles and palettes, a command palette with 8 modes, and repository logos. See [Customization](docs/CUSTOMIZATION.md).

## Get started

1. [Install Waylode](docs/INSTALLATION.md) and Git for your platform. On macOS, drag
   `Waylode.app` into `/Applications` before opening it so macOS does not run it
   under temporary App Translocation. From beta.2 the app is signed and notarized by
   Apple, so it opens normally. beta.1 is not: it installs as `GitPulse.app`, and if you
   choose to trust it, clear its quarantine attribute with:
   ```sh
   xattr -dr com.apple.quarantine /Applications/GitPulse.app
   ```
2. Complete the **9-step interactive walkthrough** on first launch (on `main`; beta.1 has a 6-step one; replay any time
   from **Help → Guided Walkthrough…** or **Settings → Appearance → Guided walkthrough**)
   to explore repositories, the five views, **Fleet** (`⌘⇧F`), **Agents** (`⌘⇧A`), the
   **Terminal Dock** (`⌃\``), Tasks, and `⌘K` power tips.
3. Review **Privacy & Permissions** (**Help → Privacy & Permissions…** or
   **Settings → Privacy & Permissions**) to verify bundle signing, macOS folder
   access, and capabilities Waylode does not request—asking for no macOS permissions at launch.
4. Open a repository and review **Trust and Open**. Trust allows its hooks,
   helpers, and project tools to run with your account permissions.
5. Connect your coding agents via **Settings → Agents → Connect your agent** to link
   the bundled MCP and hook binaries (`waylode-mcp`, 105 tools, and `waylode-hook` on `main`; `gitpulse-mcp`, 66 tools, and `gitpulse-hook` in beta.1) into `~/.local/bin`
   without needing a source checkout or Rust toolchain.

GitHub CLI, DevMap, Manvi, and local model servers are optional; install the
ones needed for the features you use (**Help → Set Up Optional Tools**). The
[first repository guide](docs/GETTING_STARTED.md) and [onboarding guide](docs/ONBOARDING.md)
walk through first launch, permissions, reviews, and multi-agent setup.

> **Headless MCP Wedge:** Already in Claude Code or Codex? Link `waylode-mcp` (105 tools on `main`) and `waylode-hook` in one click for collision radar and *Whale Sonic* code-graph queries before adopting the desktop workspace.

## Quick install & agent setup

If you installed the packaged desktop app, **Settings → Agents → Connect** symlinks the bundled `waylode-mcp` and `waylode-hook` into `~/.local/bin` without needing a source checkout or Rust toolchain, and registers the MCP server in Claude Code or Codex; **Copy setup prompt** only copies the same steps as text for your agent. The beta still bundles these as `gitpulse-mcp` and `gitpulse-hook` inside `GitPulse.app`. The `PreToolUse` hook gates run in Claude Code; Antigravity gets the plugin synced automatically (when the session alerts' configure-agents option is on; Unix) and registers no `PreToolUse` hook, and Cursor is not registered. **Help → Set Up Optional Tools** installs DevMap, the analysis suite, or Manvi interactively.

<details>
<summary>Build the complete Waylode + DevCouncil + Manvi stack from source (optional)</summary>

To build and wire up **Waylode**, **DevCouncil** (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `devcouncil`), **Manvi** (`manvi`), and MCP integrations from source on `main` (requires **Git**, **Bun 1.4.2**, **Rust 1.100+**, and **Go 1.27.4+**), paste this prompt into Claude Code, Codex, Antigravity, or Cursor (or run the fenced commands directly):

````text
Install and wire up the complete Waylode, DevCouncil, Manvi, and MCP toolchain on this machine, then verify every binary, schema, and host integration without skipping failing checks:

1. Preflight tools and checkouts:
   - Confirm `git`, `bun`, `rustc`/`cargo`, and `go` are on `PATH` (and `~/.local/bin` / Cargo / Go bin dirs are reachable).
   - Check whether sibling `GitPulse` (Waylode), `DevCouncil`, `Manvi` and `gusset` checkouts already exist; otherwise ask where to clone `https://github.com/bharathvbcr/GitPulse.git`, `https://github.com/bharathvbcr/DevCouncil.git`, `https://github.com/bharathvbcr/Manvi.git` and `https://github.com/bharathvbcr/gusset.git` into one parent directory, side by side (both Go modules point at their siblings with `replace` lines, so they must sit next to each other), and do not install system packages outside Cargo/Go/Bun user bins without asking.

2. Install Waylode MCP, hooks, and worktree/cache CLIs (`waylode-mcp`, `waylode-hook`, `waylode-worktree`, `waylode-rustc`):
   - From a Waylode checkout (or after `git clone https://github.com/bharathvbcr/GitPulse.git && cd GitPulse`):
     ```sh
     bun install --frozen-lockfile
     bun run mcp:install
     cargo install --path crates/waylode-worktree --locked --force
     ```
   - On Windows, `waylode-worktree` isn't tested yet and may not start. If it doesn't, tell me and go on without it.
   - Skip rebuilding `waylode-mcp` / `waylode-hook` from source if I already linked them from the packaged app via Settings -> Agents -> Connect in `~/.local/bin`.

3. Install all DevCouncil components (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `devcouncil`):
   - If a local `DevCouncil` checkout is present, run `bash scripts/install.sh`; otherwise install from GitHub:
     ```sh
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force devmap-cli
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force --bin dcstore dc-store
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force --bin dcverify dc-verify
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force --bin dcgrep dc-grep
     ```
   - Then build the Go orchestrator from the side-by-side checkout. `go install …@latest` fails here because the module has a `replace` line:
     ```sh
     go -C DevCouncil/backend/go_orchestrator install ./cmd/devcouncil
     ```

<!-- BEGIN GENERATED: gitpulse-readme-manvi-install -->
4. Install Manvi (`manvi` policy harness, workbench host, and managed agent runner):
   - Manvi/manvi/go.mod uses pinned pseudo-versions with zero replace directives. Install directly or from a local `Manvi` checkout:
     ```sh
     go -C Manvi/manvi install ./cmd/manvi
     ```
<!-- END GENERATED: gitpulse-readme-manvi-install -->

5. Configure MCP servers and agent plugins cleanly (preview before writing; preserve existing user-owned configs):
   - Register **either** the unified Waylode plugin (`plugins/waylode/` for Claude Code, Codex, Cursor, and Antigravity; for Antigravity, let the desktop app sync its plugin, which needs the configure-agents option on and Unix) **or** a direct `waylode` MCP registration (`waylode-mcp`), **never both** — the plugin already registers the `waylode` server (repo insights, worktree coordination, A2A messaging, collision radar, task board, and in-process `devmap_*`). Only Claude Code runs the `PreToolUse` guards.
   - Run `devmap integrate <host> --dry-run` (and `devcouncil integrate <host> --dry-run` if using the orchestrator MCP) for my active agent client(s) (`claude`, `codex`, `cursor`, `antigravity`), show me the planned file changes (noting any `not_ours` protected files), and apply only with my approval (`--apply`) so `devmap mcp` (code graph) and `devcouncil mcp` (orchestrator/leases) sit cleanly alongside `waylode-mcp`.

6. Verify end-to-end and report exact tool outputs:
   ```sh
   bun run mcp:doctor
   bun run check:schema-parity
   devmap doctor && devcouncil doctor && manvi doctor
   dcstore --version && dcverify --version && dcgrep --help >/dev/null
   ```
   - Ensure `mcp:doctor` reports matching digests for `waylode-mcp` and `waylode-hook`, and `check:schema-parity` agrees across vendored crates, `devmap`, `dcstore`, `waylode-mcp`, and `manvi`.
   - In the target repository, run `devmap paths --json` and `devmap status --json` (and `devmap build --manifest` if missing or stale).

Report what succeeded, what could not run, exact paths of installed binaries, and any MCP/plugin config changes made or awaiting approval.
````

</details>

## Five views, one workspace

Waylode has 5 application views on `main` (4 in beta.1, which has no Mavi) with 11 specialized sections at HEAD. Each view keeps related sections together.

| View | What you do here | Sections |
| --- | --- | --- |
| **Work** | Track work in flight, resolve conflicts, organize tasks | Overview · Remote · Tasks |
| **Mavi** *(`main`, not in beta.1)* | Work with a Claude Code agent as a conversation, here or on an SSH host: approve each tool call against the change it proposes, and review what every turn changed | One pane: threads · conversation · changes |
| **Code** | Browse, search and blame files, explore structure | Explorer (with Search and Blame toggles) · Map |
| **History** | Follow commits, review changes, find recovery points | Graph (commits, HEAD moves — the reflog — or regression suspects) · Diff |
| **Insights** | Inspect activity, coverage, dependencies, secrets, and disk usage | Pulse · Coverage · Health · Storage |

Graph's three lists and Diff share the selected commit; Explorer and Blame share the selected
file; Overview embeds branch stack hierarchy. **Fleet** compares repositories across the workspace (up to 1,000 open repository tabs, with at most 24 repositories watched at once and 24 recent repositories remembered),
**Tasks** opens global and saved-workspace boards with swimlanes and WIP limits, and the **Dock** stays available across views.

## From a change to the next step

- **Review and commit.** Canvas commit graph (`34.51 ms` linear / `22.94 ms` merge-heavy lane solve and `57.94 ms` window assembly on 100,000 synthetic commits on `local-macos-aarch64`; git walk, `28.20 ms` serialize, and `137.45 ms` decode are separate — see [performance notes](docs/PERFORMANCE.md)), unified and side-by-side diffs,
  word highlighting, symbol-grouped diff hunks, image comparisons, selective staging,
  stash previews, a three-way conflict resolver, and structured patch-brief commit
  phrasing with on-device Apple Intelligence fallback.
- **Manage worktrees and branches.** Persisted branch churn on branch mutations,
  DevMap-guided `--cone` sparse worktrees, `StackedStore` zero-copy DevMap base snapshots (`stack_lease.json` + sealed `0444` `base.sqlite`) with lazy per-worktree Tree-sitter `delta.sqlite` overlays (reads are in-process; building them needs the separately installed `devmap` CLI),
  APFS copy-on-write dependency cache sync (`node_modules`, `target`, `.venv`; one cloned `target` held 1.8 MB of private bytes out of 66 GB logical vs 26.7 GB cold build on Waylode's own repo — single manual observation on 2026-11-14, not an automated benchmark baseline), an opt-in `waylode-rustc` (`RUSTC_WRAPPER`)
  shared crate cache in the separately installed `waylode-worktree` CLI (the app itself does not use it), an AIMD batched Land Queue that lands several branches in one atomic update (`cmd_worktree_merge_batch`, `waylode-worktree land-batch`, and `waylode_worktree_merge_batch` via `git merge-tree --stdin`; the Worktrees panel, CLI and MCP on `main`; `verify_in_scratch` is on by default in MCP and cannot be turned off for a protected branch), a CLI/MCP tool (`waylode_land_proposals`) that lists and sweeps conflict proposals under `refs/gitpulse/proposals/` (no shipped path creates one yet), `git replay` stack restacking (needs Git 2.53) from the Work view's stack viewer, parallel agent coordination bus and 3-layer CSR/ODB collision radar (`waylode-worktree` CLI & `waylode-mcp`),
  dead-branch cleanup with authorized delete actions, macOS pre-exec background QoS band isolation,
  named localhost routes via portless, and trust-gated lifecycle hooks.
- **Organize the work.** Quick add parses priority, labels, owner, repository,
  due date, and notes. Board views with swimlanes (grouped by owner or label),
  saved views, column WIP limits, column "Load all" paging until the board holds 2,000 cards, with
  persistent reload depth, named hidden repository notices, task checklists with done states, cross-task links
  (parent, blocks, related, duplicate), the Archive dock with Deleted recovery,
  review drafting suggestions, and agent terminal handoff with per-launch model selection.
- **Explore and search the code.** File navigation and blame are built in. High-speed
  repository-wide text search (`git grep` over working tree or revisions with honest
  cancellation and truncation reporting). Add DevMap for structural navigation,
  symbol search, symbol-level collision detection, dependencies, impact, and candidate tests.
- **Inspect the repository.** Universal coverage reports across 7 formats (LCOV, Cobertura,
  Go cover, Istanbul, JaCoCo, Clover, SimpleCov; a coverage.py `.coverage` database is
  detected and asks for an export), multi-ecosystem dependency audits (`cargo-audit`,
  `npm audit`, `pip-audit`, `govulncheck`) with `cargo deny` and `cargo crev` parsers,
  redacted secrets scanning (in-process by default, Kingfisher as the deep scan) that locates each finding against Git, storage
  cleanup previews, and Pulse activity summaries distinguish results from scans that did not run.
  Capped results identify their limits.
- **Work from the desktop.** Native menus, a command palette (`⌘K`), the Dock (Shell, Agents and Console, with the Explorer beside Shell)
  with expanded view isolation, WebGL context caching, DEC 2026 frame synchronization, and configurable bell prompts that reports what each session is running, reflog recovery (`reset --keep`), GitHub pull
  request actions (review, comment, approve, merge pinned to viewed commit), colour-coded repository
  tabs and collapsible inactive groups that survive a restart, and an optional macOS menu-bar status popover keep
  frequent actions close. Background windows stop their timers instead of polling.

The [feature reference](docs/FEATURES.md) describes each surface and its limits.
The [changelog](CHANGELOG.md) records release changes; [open qualification](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md)
tracks remaining platform, provider, and performance checks.

### Measured commit-graph pipeline baselines

<!-- perf-table:start commit-graph-summary -->
| Host class | Mode | Commit | Bench | Row | min-of-N | Counters |
| --- | --- | --- | --- | --- | ---: | --- |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver linear 100k` | 34.51 ms | connections=99999, merges=0, rows=100000, width=1 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver merge-heavy 100k` | 22.94 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `assemble 100k` | 57.94 ms | connections=108332, rows=100000 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `serialize 100k` | 28.20 ms | payload_bytes=52395766, rows=100000 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `decode 100k` | 137.45 ms | payload_bytes=52395766 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 606.00 ms | rows=100001 |
| `linux-x86_64` | smoke (N=3) | `20ffb148` | `graph_diff` | `lane_solver linear 100k` | 203.55 ms | connections=99999, merges=0, rows=100000, width=1 |
| `linux-x86_64` | smoke (N=3) | `20ffb148` | `graph_diff` | `lane_solver merge-heavy 100k` | 184.51 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `linux-x86_64` | smoke (N=3) | `20ffb148` | `graph_window` | `assemble 100k` | 237.83 ms | connections=108332, rows=100000 |
| `linux-x86_64` | smoke (N=3) | `20ffb148` | `graph_window` | `serialize 100k` | 120.26 ms | payload_bytes=52395766, rows=100000 |
| `linux-x86_64` | smoke (N=3) | `20ffb148` | `graph_window` | `decode 100k` | 917.65 ms | payload_bytes=52395766 |
| `linux-x86_64` | smoke (N=3) | `20ffb148` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 1.84 s | rows=100001 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver linear 100k` | 34.51 ms | connections=99999, merges=0, rows=100000, width=1 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver merge-heavy 100k` | 22.94 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `assemble 100k` | 57.94 ms | connections=108332, rows=100000 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `serialize 100k` | 28.20 ms | payload_bytes=52395766, rows=100000 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `decode 100k` | 137.45 ms | payload_bytes=52395766 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 606.00 ms | rows=100001 |

_Generated by `node scripts/generate-perf-docs.mjs` from `src-tauri/benches/baselines/*.json`. Full methodology, host load, and real-repository / soak harnesses live in [docs/PERFORMANCE.md](docs/PERFORMANCE.md)._
<!-- perf-table:end -->

![DevMap dependency map as a globe, with main.rs selected and its connections traced](docs/assets/devmap-globe.webp)

| Task board | Agents |
| --- | --- |
| ![Task board with backlog, ready, in-progress, review and done columns](docs/assets/tasks-board.webp) | ![Agents view listing every agent session and its checkout](docs/assets/agents-tree.webp) |
| Agent inbox | Secrets check on commit |
| ![Peer inbox with an overlap notice between two agent sessions](docs/assets/agent-inbox.webp) | ![A commit blocked by the secret scan before anything was committed](docs/assets/guard-secret-blocked.webp) |
| Blast radius | Local CI on affected tests |
| ![Diff view with the blast radius of a change](docs/assets/blast-radius.webp) | ![CI:local report running only the one affected test file](docs/assets/ci-local-affected.webp) |
| Conflict editor | Terminal splits |
| ![Three-way conflict editor resolving a README merge conflict](docs/assets/conflicts.webp) | ![Dock split into three terminals](docs/assets/terminal-splits.webp) |

Screenshots are captures from the macOS app; appearance varies by release and platform. Names of
private repositories are blurred.

## Local state and explicit permissions

Repository and task state are stored locally. Waylode enforces a **3-layer permission architecture**
that you can inspect and manage in **Settings → Privacy & Permissions** (or **Help → Privacy & Permissions…**):

1. **macOS Privacy & Security (OS-enforced; asks for no macOS permissions at launch):**
   - **Files & Folders** (Desktop, Documents, Downloads): requested by macOS on demand only when you pick a repository in one of those folders.
   - **Notifications**: opt-in for agent attention, blocked work, and build completions.
   - **Full Disk Access** (optional): never required for normal repos; only needed if you inspect protected system/Time Machine paths.
   - **Automation**: requested by macOS on demand only if external scripts or agents send Apple events to Waylode.
   - **Login Items & Background Activity**: opt-in only for **Launch at login** and the optional background hygiene LaunchAgent.
2. **Waylode Repository Trust (per-repository execution boundary):**
   - Opening a repository requires an explicit **Trust and Open** decision. Untrusted tabs stay out of Git hooks, helpers, lifecycle hooks, watchers, and MCP mutations.
   - The MCP server never grants repository trust. On macOS only the desktop app grants or revokes it; on a headless Linux host (built from source, no Linux build is published) `waylode-mcp trust` does, run in a terminal by the person, and an agent running as the same user could get past its agent check. A worktree is not an OS sandbox, and policy verdicts preserve **unchecked** separately from **allowed**.
3. **Capabilities Waylode does not request:**
   - **No** Camera, Microphone, Screen Recording, Accessibility / Input Monitoring (keylogging), or Contacts / Calendar / Photos. Local-first; no analytics dependency is added (full network audit pending).

Git remotes, GitHub operations, Firebase App Hosting checks you ask for,
optional tool downloads, release checks, and configured agent providers can use the
network.

Built-in AI (commit messages, explanations, branch names, health and coverage plans)
runs on whatever Manvi itself is set to (`manvi use`), through Manvi's
`work.assist.complete`: a local model server in local mode, the Claude API in cloud
mode, and only in cloud mode does a diff leave the machine. Cloud mode has to be
chosen: with nothing saved, Manvi reports its built-in default (cloud) and Waylode
does not follow it. It uses its own loopback client instead, which asks before it
sends anything to a server it found, until a mode is chosen in the Manvi pane or with
`manvi use`. The loopback client is also the fallback when Manvi is not installed or
is too old. Task enhancement and agent
runs use their configured provider; supported Mac builds can also use Apple
Intelligence for task titles and descriptions. These are distinct execution paths.

Read the [onboarding and permissions guide](docs/ONBOARDING.md) and the
[security and trust model](docs/SECURITY.md) before configuring agents.

## Architecture

DevCouncil is **components and modules**. Manvi wraps them. Waylode uses Manvi
for policy, workbench, and agent hosting, and selected DevCouncil components
for code intelligence. Modules can be updated independently.

```mermaid
flowchart TB
    subgraph Frontend["Svelte 5 Frontend (Runes & TS)"]
        direction LR
        Views["5 Views · 11 Sections<br/>(Work, Mavi, Code, History, Insights)"]
        Canvas["GPU HTML5 Canvas<br/>Commit Graph"]
        TerminalDock["PTY Dock<br/>(portable-pty)"]
    end

    subgraph IPC["Tauri 2 IPC Seam"]
        Bridge["invoke('cmd_*') — 552 Handlers<br/>Zero-Drift Pre-Commit & CI Contracts"]
    end

    subgraph Backend["Rust Backend (Tauri 2 / Rayon)"]
        direction TB
        GitEngine["Git Sandbox & CLI Reader"]
        LaneSolver["Topological Lane Solver"]
        Analyzers["Coverage, Health & LOC"]
        Ledger["Durable WAL Event Ledger"]
        Headless["Headless Binaries<br/>(waylode-mcp · wayloded · waylode-hook · waylode-ptyd)"]
    end

    subgraph Integrations["Modular Integrations & Local Tools"]
        direction TB
        subgraph ManviWrap["Manvi (Wraps DevCouncil Modules)"]
            ManviSidecar["manvi serve --posture host<br/>(policy gate: 8 decision statuses & workbench DB)"]
        end
        subgraph DevCouncilMods["DevCouncil & DevMap"]
            Vendored["Vendored Readers<br/>(devmap-store, devmap-query, dc-store)"]
            DevMapCLI["devmap CLI & daemon socket<br/>(build --manifest, search, impact)"]
        end
        subgraph LocalTools["Local Machine"]
            CLI["git & gh CLI"]
            LocalLLM["Loopback-Only LLMs<br/>(Ollama / LM Studio)"]
        end
    end

    Frontend --> Bridge
    Bridge --> Backend
    Backend --> ManviWrap
    Backend --> DevCouncilMods
    Backend --> LocalTools
```

See [architecture](docs/ARCHITECTURE.md) for ownership and contracts, and
[module integration](docs/MODULE_INTEGRATION.md) for the boundaries between projects.
Waylode succeeds the deprecated [LiquiTask](https://github.com/bharathvbcr/LiquiTask)
workbench; this does not imply complete feature parity.

## Build and contribute

Use Bun 1.4.2, Node.js 22.x (22.12 or newer), Rust 1.100+ (stable), Go 1.27.4 (for `gusset:check`), Git, and your platform's native
build tools. The [contributor guide](CONTRIBUTING.md) covers setup and platform prerequisites.

```sh
git clone https://github.com/bharathvbcr/GitPulse.git
cd GitPulse
bun install --frozen-lockfile
git config core.hooksPath .githooks
bun run tauri dev
```

| Command | Purpose |
| --- | --- |
| `bun run check` | Svelte and TypeScript checks |
| `bun run test` | Frontend and contract tests |
| `bun run test:tz` | Local-time frontend tests across `America/New_York`, `Pacific/Auckland`, and `Asia/Kolkata` |
| `bun run check:ipc` | Match frontend calls to the native command registry |
| `bun run check:types` | Compare the coverage payload types between Rust and TypeScript |
| `bun run check:release` | Check version manifest consistency |
| `bun run check:workflows` | Lint the GitHub Actions workflow definitions |
| `bun run test:browser:all` | Browser regressions under headless Chrome |
| `bun run test:webkit:all` | The same regressions under WKWebView (macOS only) |
| `bun run build` | Build the frontend bundle |
| `bun run tauri build` | Build native bundles for the host |
| `bun run ci:local` | The gates in `scripts/ci-local.mjs`: contracts, both renderers, format, clippy, Rust and frontend tests, coverage floors and the gusset check. It deletes the ~50 GiB instrumented coverage build when it is done with it; set `CI_LOCAL_KEEP_COVERAGE_BUILD=1` to keep it. It does not run `bun audit`, `cargo deny` (`bun-audit.yml`), the Go `vet` and `-race` jobs, the scheduled deep and parallel-test workflows, or the Linux and Windows builds, which only CI runs |

The browser regressions run twice in CI — under Chrome on Linux and under
WKWebView on macOS — because the two engines disagree often enough to matter: a
fixture can pass under one and fail under the other. `ci:local` runs both for
that reason, so prefer it over the individual commands before opening a pull
request.

A frontend build alone does not qualify the native application. Follow the
[release procedure](CONTRIBUTING.md) before publishing a build.

## Documentation

The [documentation index](docs/README.md) organizes user guides, integration
references, contributor contracts, and historical evidence. Start with
[installation](docs/INSTALLATION.md), [your first repository](docs/GETTING_STARTED.md),
[feature reference](docs/FEATURES.md), [tasks and workspaces](docs/TASKS_AND_WORKSPACES.md),
or [zero-copy agentic worktrees](docs/ZERO_COPY_AGENTIC_WORKTREES.md).

Bug reports, documentation, design, tests, and code contributions are welcome.
See [CONTRIBUTING.md](CONTRIBUTING.md) and [good first issues](docs/GOOD_FIRST_ISSUES.md).

### Getting help

Questions and open-ended proposals go to
[Discussions](https://github.com/bharathvbcr/GitPulse/discussions) — ask in
**Q&A**, where an answer can be marked accepted, or start in **Ideas**. Bugs,
scoped feature requests, and adapter proposals go through
[issues](https://github.com/bharathvbcr/GitPulse/issues/new/choose), which has a
template for each. Suspected vulnerabilities are the exception: report those
through GitHub Security Advisories as described in the
[security and trust model](docs/SECURITY.md), not as a public issue.

The bug template asks for a diagnostics report: open the command palette and
run **Open Diagnostics**, then use its copy button, which collects the version,
platform, and recent log lines. Read it before pasting — it can contain
repository paths.

### Contributors

Every kind of contribution is recognised here, not only code — documentation,
design, bug reports, testing, reviews, and ideas all count under the
[all-contributors](https://github.com/all-contributors/all-contributors)
specification. The list below is generated from `.all-contributorsrc`.

<!-- ALL-CONTRIBUTORS-LIST:START - Do not remove or modify this section -->
<!-- prettier-ignore-start -->
<!-- markdownlint-disable -->
<!-- ALL-CONTRIBUTORS-LIST:END -->
<!-- markdownlint-restore -->
<!-- prettier-ignore-end -->

To add someone (including yourself), comment on any issue or pull request:

```
@all-contributors please add @username for code, doc
```

The bot opens a pull request updating this section and `.all-contributorsrc`.
See the [emoji key](https://allcontributors.org/docs/en/emoji-key) for contribution
types.

---

## Topics, Tags & Discoverability

| Category | Metadata / Values |
| --- | --- |
| **GitHub Topics** | `code-intelligence`, `commit-graph`, `desktop-app`, `developer-tools`, `devtools`, `git`, `git-client`, `git-gui`, `local-first`, `mcp`, `merge-conflicts`, `reflog`, `rust`, `svelte`, `svelte5`, `terminal`, `test-coverage`, `open-source`, `waylode` |
| **Tech Stack** | Rust (Tauri 2, Rayon), Svelte 5 (Runes), TypeScript, Tailwind CSS, portable-pty, DevMap, Manvi |
| **Target Platforms** | Tested on macOS (universal build). beta.2 also publishes Linux x64 and arm64 (`.AppImage`, `.deb`) and Windows x64 and arm64 (`.msi`, `.exe`) installers, built and covered by CI, with one scripted Windows 11 x64 run and no hand test on Linux or Windows on Arm; the Windows installers are not code-signed. |
| **License & Privacy** | Dual-licensed (`MIT OR Apache-2.0`) · Local-first · No analytics dependency added · Network only for git remotes, GitHub, release checks, tool downloads and providers you configure ([Privacy](PRIVACY.md) · [Telemetry](TELEMETRY.md)) |

---

## License & Acknowledgements

Dual-licensed under either the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE) (`MIT OR Apache-2.0`), at your option — see [LICENSE](LICENSE). See [NOTICE](NOTICE) for third-party and vendored crate attributions, [PRIVACY.md](PRIVACY.md) and [TELEMETRY.md](TELEMETRY.md) for privacy and telemetry notices, and [docs/LEGAL_CHECKLIST.md](docs/LEGAL_CHECKLIST.md) for legal posture. The Waylode name, its former name `GitPulse`, and their logos are not covered by the MIT or Apache-2.0 licenses; see [TRADEMARKS.md](TRADEMARKS.md).

- **[The Tauri Programme (`tauri-apps`)](https://github.com/tauri-apps/tauri)** (`tauri`, `wry`, `tao`, `muda` — Apache-2.0 OR MIT) — Desktop shell runtime and patched crates under `src-tauri/framework/`.
- **[webkit2gtk-rs](https://github.com/tauri-apps/webkit2gtk-rs)** (`The Gtk-rs Project Developers` & `Antoni Boucher`, MIT), **[libappindicator-rs](https://github.com/qDot/libappindicator-rs)** (`Kyle Machulis / qDot`), and **[notify](https://github.com/notify-rs/notify)** (`Félix Saparelli & contributors`).
- **[MarkDev](https://github.com/bharathvbcr/MarkDev)** (`bharathvbcr/MarkDev`, MIT) — Embedded Rust Markdown/math/diagram rendering pipeline under `src-tauri/vendored/markdev-{md,html,highlight,vault}`.

© 2026 Bharath Chandra Vaddaram
