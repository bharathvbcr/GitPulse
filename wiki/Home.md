# Waylode Wiki

**Waylode (also called "Whale") is a workspace, not a chat window: a local-first command centre for agentic coding.** It is built for the agentic era and gives the same information and the same tools to the people and to the agents doing the work. It launches Claude Code, Codex, Antigravity, Grok, and Manvi side by side across your repositories. An agent can get its own worktree (a task attempt when you choose one or the checkout is busy, the dock's **Isolated Worktree Agent Split…**, or Claude Code's own worktrees through Waylode's hook) with a code map built by the separately installed `devmap` CLI. Claude Code agents also get Manvi's command gate and the collision hook. A full Git client, a task board and a terminal sit in the same window. A native Rust backend (Tauri 2) owns every privileged operation; a Svelte 5 frontend renders the graph, diffs, and audits. Nothing is sent to a Waylode server. Waylode is free and dual-licensed under `MIT OR Apache-2.0`. It is tested on macOS; beta.1 is macOS only, and CI is configured for Windows and Linux, but nothing for them is published or tested.

Key coordination and `HEAD` highlights:
- **DevMap Code Graph (*Whale Sonic*):** DevMap graph reads in-process, with zero-copy `StackedStore` worktree sharing (`stack_lease.json` + sealed `base.sqlite` + lazy Tree-sitter `delta.sqlite`); building the index and overlays needs the separately installed `devmap` CLI, and without it these features are unavailable. Layered blast radius that flags unattributed calls, backward regression suspects, confidence-tiered dead symbols (`0.9` for Go, Rust and TS/TSX only vs `0.4`), affected tests, and scoped `CI:local`.
- **A2A Peer Bus (*Whale Song*):** A peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_*`; live delivery to Claude Code and Antigravity sessions Waylode launched; Codex and Cursor sessions get messages at hook boundaries (`peer-inbox`, on `main`)), structured asks (`waylode_inbox_*`, any MCP client), file/symbol claims (Claude Code edits, `main`: a claim from another live session in the last 5 minutes asks by default; `enforce` denies), and a 3-layer CSR/ODB collision radar that agents check on demand (`waylode_worktree_radar`); a Claude Code `PreToolUse` hook asks before an edit to a file another worktree has uncommitted changes to, but only informs when DevMap shows different symbols or its index is stale. `waylode_kickoff_agent` posts a handoff thread, registers claims and moves the card for a `claude`, `agy` or `codex` lane (starting the lane in a Waylode terminal only with its `spawn` argument, macOS), and `waylode_merge_conflicts` / `waylode_landed` predict and report merges (each pair of worktrees, up to every pair of 128).
- **Fleet & Agents Tree (*Whale Pod*):** Workspace-wide Fleet grid (`⌘⇧F`, up to 1,000 open tabs / 24 watched) and collapsible Agents plane (`⌘⇧A`) detecting live Claude Code, Codex, Antigravity, DevCouncil, and Manvi sessions (including sessions Waylode did not launch; not Grok), alongside Manvi chat threads (Claude Code only; `main`, not beta.1). On `main`, an app-wide notice lists sessions a crash or reboot cut off, and **Reopen all** relaunches the Claude Code and Antigravity ones with resume.
- **Land Queue & Checkpoints:** AIMD batched Land Queue that lands several branches in one atomic update (`git merge-tree --stdin`; the engine, `waylode-worktree land-batch` CLI, and `waylode_worktree_merge_batch` MCP tool and a button in the Worktrees panel are on `main`, not in beta.1), `git replay` stack restacking on `main`, a CLI/MCP tool (`waylode_land_proposals`) that lists and sweeps conflict proposals (no shipped path creates one yet), and opt-in Turn Checkpoints (Linux and Windows on `main` only; Claude Code at turn start and end, Antigravity at turn end; toggle under **Settings → Agents → Agent safety and checkpoints** or in the Turn checkpoints panel, with guarded **Restore** and `waylode_checkpoint_restore`) with CAS pre-op undo snapshots (Claude Code's gated git commands, best effort, and some of Waylode's own operations) and WAL provenance.
- **Guards, load and review:** Manvi's command gate (eight statuses in Waylode) and Signal Guard cover Claude Code (Waylode's Antigravity plugin registers no `PreToolUse` hook, since Antigravity supports one but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes; the Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did; Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin; Grok gets none). Launch admission refuses, rather than queues, on memory pressure, swap, compressor or low disk, with a human-only **Admit anyway** (two minutes, after a system dialog). On `main`, pressure relief lowers priority and can pause (`SIGSTOP`) the heaviest build subtree of a Waylode-launched session, resuming it when memory recovers. An opt-in, off-by-default, per-repository review gate (beta.1 and `main`) blocks merging or cherry-picking an agent attempt's commits until a person records a review.

**Product stack.** [DevCouncil](https://github.com/bharathvbcr/DevCouncil) is components and modules. [Manvi](https://github.com/bharathvbcr/Manvi) wraps them. Waylode uses Manvi for policy, workbench, and agent hosting, and DevCouncil modules for code intelligence. Update them independently; this app does not require the whole suite.

Waylode is also the successor to the deprecated [LiquiTask](https://github.com/bharathvbcr/LiquiTask) agentic task workbench. New boards and agent handoff belong here.

[Website](https://waylode.vbcr.dev/) · [Releases](https://github.com/bharathvbcr/GitPulse/releases) · [Repository](https://github.com/bharathvbcr/GitPulse)

![Waylode: a Claude Code agent working in a worktree, with Follow agent showing each file it edits](https://raw.githubusercontent.com/bharathvbcr/GitPulse/main/docs/assets/hero-agents.webp)

[Complete documentation index](https://github.com/bharathvbcr/GitPulse/blob/main/docs/README.md)

## What sets Waylode apart

Across the agentic workspaces, editors, terminals, Git clients, code-index tools and coordination tools we checked against official documentation and public repositories on `2026-11-27` and `2026-11-28`, none combined all six of these capabilities in one local-first native app (sources in [Why Waylode](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)). "Not found" below means not found in the pages we read, not that no product has it:

| Differentiator | Outcome & Shipped Mechanism | Typical ADE Gap (`2026-11-28`; "not found" = not in the pages we read) |
| --- | --- | --- |
| **1. Code Index Integration (*Whale Sonic* · DevMap)** *(`StackedStore` in beta.1 and on `main`)* | **Any agent that asks sees what an edit breaks before writing.** Sealed `base.sqlite` + lazy Tree-sitter `delta.sqlite` overlays across the worktrees Waylode creates for agents (`StackedStore`, read in-process; built by the separately installed `devmap` CLI), layered blast radius that flags unattributed calls, regression suspects, `0.9`/`0.4` dead symbols, and affected tests + scoped `CI:local`. | No major ADE we checked documents blast radius + affected tests for its agents (open-source MCP servers such as codebase-memory-mcp and CodeGraph do). One shared index with each worktree's uncommitted edits layered on top was **not found**. |
| **2. Cross-Vendor A2A & 3-Layer Collision Radar (*Whale Song* & *Whale Pod*)** | **Stop parallel agents from colliding—across vendors.** Unlaunched session discovery (`claude`, `codex`, `antigravity`, `devcouncil`, `manvi`), a peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_*`; live delivery to Claude Code and Antigravity sessions Waylode launched), structured asks (`waylode_inbox_*`), lane bus, **Send to agent** (a live Claude Code or Antigravity session, or a Manvi managed run), 3-layer CSR/ODB radar checked on demand (`waylode_worktree_radar`), claims (Claude Code edits, `main`: they ask by default in a shared checkout; `enforce` denies), and a Claude Code `PreToolUse` hook that asks before an edit to a file another worktree has uncommitted changes to, but only informs when DevMap shows different symbols or its index is stale. | MCP Agent Mail has cross-vendor messaging and path-glob reservations. A collision warning that checks the call graph, not just file paths, was **not found**. |
| **3. Pure-ODB Merge Train & `git replay` Stack Restacking** *(on `main`, not in beta.1)* | **Land several agent branches in one atomic update without thrashing your working tree.** AIMD batched Land Queue (`merge-tree --stdin`; `land-batch` CLI and `waylode_worktree_merge_batch` MCP tool on `main`), a CLI/MCP tool (`waylode_land_proposals`) that lists and sweeps conflict proposals (`refs/gitpulse/proposals/`; no shipped path creates one yet), and `git replay` stack restacking from the Work view's stack viewer (needs Git 2.53; linked worktrees have to be clean). | Hosted merge queues (GitHub, Graphite, Mergify) batch PRs after push. Local, pre-push batch landing of agent worktrees was **not found** in the agent workspaces we checked. |
| **4. Load & Agent Scheduler** | **Run many agents without melting your Mac.** Refuses (does not queue) a terminal or task agent launch on memory pressure, swap, compressor or low disk by default, with a human-only **Admit anyway** (two minutes, after a system dialog); heavy cargo/go builds queue for slots; build slot leases & queue (sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix), one-click parking of idle Claude Code and Antigravity sessions Waylode launched, macOS QoS isolation + shared git spawn gate, live host-load strip, plus APFS `clonefile` CoW caches (`worktrunk` ships CLI CoW without an ADE or load governor). | Claude Code stops idle sessions once memory stays low (after the fact). Documented admission control with a human override was **not found** (Conductor's 0.96.0 notes show it gates starting subagents and new chats on memory pressure). |
| **5. Verification-Gated, Agent-Writable Task Board** | **Follow-up bugs become verified cards, not lost scroll-back.** Five-column cross-repo Kanban (up to 2,000 cards per fill), launch-from-card tracking, `waylode_add_task` dup-gated + `expected_revision`, and `Done` gated on passed `HEAD` verification. | Agents can file tasks elsewhere (Vibe Kanban's MCP server issue tools, which need a self-hosted Vibe Kanban cloud; Beads). A built-in `done` gate on passed `HEAD` verification was **not found**. |
| **6. Manvi Guards, Provenance & Full Native Git GUI** *(Manvi chat threads on `main`, not in beta.1)* | **Policy gates, undo snapshots, and a full Git GUI in one native window.** command gate (eight statuses) (Claude Code; Cursor when you turn it on), `HostScope` fences, person-granted `.git` inode-bound trust, `dc-redact` on commits and pushes Waylode makes, CAS pre-op undo (Claude Code's gated git commands on macOS, best effort, and some of Waylode's own operations), opt-in Turn Checkpoints, WAL provenance, persistent `waylode-ptyd` + Browser pane, Manvi chat threads (Claude Code only; `main`), and `~41 ms` lane solve on 100k synthetic commits. | Electron ADEs lack a full Git GUI, CAS undo, WAL provenance, and command gate (eight statuses); native Git GUIs lack agent A2A, code graphs, and load schedulers. |

## Start here

| I want to… | Go to |
| --- | --- |
| Install a pre-built app | [[Installation]] |
| Open a repository and find my way around | [[Getting Started]] |
| Complete the walkthrough (9 steps on `main`, 6 in beta.1) & check macOS permissions | [Onboarding & permissions](https://github.com/bharathvbcr/GitPulse/blob/main/docs/ONBOARDING.md) (`Help → Guided Walkthrough…` · `Help → Privacy & Permissions…`) |
| Understand the views (five on `main`, four in beta.1) | [[Views]] |
| Organize tasks and saved workspaces | [Tasks and workspaces](https://github.com/bharathvbcr/GitPulse/blob/main/docs/TASKS_AND_WORKSPACES.md) |
| Look up a shortcut | [[Keyboard Shortcuts]] |
| Run agents: launch, guards, messaging, collisions | [Agents guide](https://github.com/bharathvbcr/GitPulse/blob/main/docs/AGENTS_GUIDE.md) |
| Connect an agent (MCP) and look up tools | [[MCP and Agents]] |
| See how Waylode compares with other tools | [Why Waylode](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md) |
| Contribute or build from source | [[Development]] |
| Understand the security model | [[Security]] |

## How the app is organized

Five **views** on `main` (four in beta.1, which has no Manvi), each a header tab. Sections inside a view are lenses on the same subject — switching Graph → Diff keeps the commit you selected.

```mermaid
flowchart LR
    subgraph Views["The five views"]
        Work["Work — Dashboard · Remote · Tasks"]
        Manvi["Manvi — Claude Code conversations (main)"]
        Code["Code — Explorer (Search and Blame toggles) · Map"]
        History["History — Graph (commits / HEAD moves / suspects) · Diff"]
        Insights["Insights — Pulse · Coverage · Health (includes Secrets) · Storage"]
    end
    subgraph Beside["Not views"]
        Tasks["Tasks — global and saved-workspace boards"]
        Agents["Agents plane — checkouts, terminals, task attempts"]
        Terminal["Terminal dock"]
        Fleet["Fleet — every open repository"]
    end
```

**Fleet** (`Command/Ctrl+Shift+F`), the **Agents plane** (`Command/Ctrl+Shift+A`), **Tasks** and the **terminal dock** (<kbd>Ctrl</kbd>+<kbd>`</kbd>) are not views. Fleet is workspace-scoped; the terminal survives view switches because it is a dock, not a page.

## Design rules you will see on screen

Waylode refuses to present a missing measurement as a clean result:

- A worktree that was not scanned does not show `0` dirty files.
- A coverage or audit cell is a **value**, **not scanned**, or **could not read** — never a reassuring zero.
- A policy check that could not run is **unchecked**, never **allowed**.
- Totals name what they could not count.

## In-repo documentation

This wiki is the GitHub-facing guide. Longer technical write-ups live in the repository:

- [README](https://github.com/bharathvbcr/GitPulse/blob/main/README.md)
- [Onboarding & permissions](https://github.com/bharathvbcr/GitPulse/blob/main/docs/ONBOARDING.md)
- [Architecture](https://github.com/bharathvbcr/GitPulse/blob/main/docs/ARCHITECTURE.md)
- [Tasks and workspaces](https://github.com/bharathvbcr/GitPulse/blob/main/docs/TASKS_AND_WORKSPACES.md)
- [Features by area](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md) and the [view reference](https://github.com/bharathvbcr/GitPulse/blob/main/docs/VIEW_REFERENCE.md)
- [Why Waylode](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)
- [Agents guide](https://github.com/bharathvbcr/GitPulse/blob/main/docs/AGENTS_GUIDE.md)
- [Contributing](https://github.com/bharathvbcr/GitPulse/blob/main/CONTRIBUTING.md)
- [Security](https://github.com/bharathvbcr/GitPulse/blob/main/docs/SECURITY.md)
- [Changelog](https://github.com/bharathvbcr/GitPulse/blob/main/CHANGELOG.md)
