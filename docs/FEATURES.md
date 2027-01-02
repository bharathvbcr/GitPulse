# Waylode features

[Documentation index](README.md) · [Getting started](GETTING_STARTED.md) · [Onboarding & permissions](ONBOARDING.md) · [Installation](INSTALLATION.md) · [Why Waylode](WHY_WAYLODE.md) · [Agents guide](AGENTS_GUIDE.md) · [View reference](VIEW_REFERENCE.md)

This page lists what Waylode (also called "Whale") does, by area. Everything outside the [Coming](#coming) section is in the
code on `main` today. Some features were added after `v0.2.0-beta.1` (which installed as `GitPulse.app` with `gitpulse-*` binaries); those are marked "on `main`, not in beta.1". `v0.2.0-beta.2` was cut from `main` after them, but this page has not been rechecked feature by feature against that tag. For controls, prerequisites and limits of each view, see the
[view reference](VIEW_REFERENCE.md). Waylode is hand-tested on macOS. beta.1 is macOS only; beta.2, not yet published, adds Windows and Linux installers that CI builds and tests but nobody has hand-tested, so some features below may behave differently or be missing there.

On `main` Waylode has 5 views (4 in beta.1, which has no Manvi) and 11 sections at HEAD: **Work** (Dashboard, Remote, Tasks), **Manvi** (on `main`, not in beta.1: a single pane of agent conversations and their changes), **Code** (Explorer, Map),
**History** (Graph, Diff) and **Insights** (Pulse, Coverage, Health, Storage). Fleet, the Agents plane and
the terminal dock sit beside them. The native layer exposes 659 commands to the frontend (at HEAD).

Contents: [1. One workspace](#1-one-workspace-for-every-project) · [2. Agent control plane](#2-agent-control-plane) ·
[3. Agent guards](#3-agent-guards-with-manvi) · [4. Code intelligence](#4-devcouncil-and-devmap-code-intelligence-whale-sonic) ·
[5. Task board](#5-task-board) · [6. Remote and GitHub](#6-remote-and-github) · [7. Git client](#7-git-client) ·
[8. Files and code](#8-files-and-code) · [9. Insights](#9-insights) · [10. Load scheduler](#10-load-scheduler) ·
[11. Terminal](#11-terminal) · [12. Customization](#12-customization) · [13. Platform](#13-platform) ·
[Coming](#coming)

## Signature Differentiators

Jump straight to the six capabilities that, combined, distinguish Waylode from the ADEs, editors, terminals, Git clients and agent tools checked on `2026-11-27` and `2026-11-28` (see [Why Waylode](WHY_WAYLODE.md)). The merge train's engine, CLI, `waylode_worktree_merge_batch` MCP tool and the button in the Worktrees panel are on `main`:

| Differentiator | Core Shipped Mechanisms | Section |
| --- | --- | --- |
| **Code Index Integration (*Whale Sonic*)** | `StackedStore` (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy Tree-sitter `delta.sqlite`), layered blast radius that flags unattributed calls (`walk_incomplete`), regression suspects, `0.9`/`0.4` dead symbols, affected tests + scoped `CI:local` | [4. Code intelligence](#4-devcouncil-and-devmap-code-intelligence-whale-sonic) |
| **Cross-Vendor A2A & 3-Layer Radar (*Whale Song* / *Whale Pod*)** | Discovery of live sessions Waylode did not launch (Claude Code, Codex, Antigravity, DevCouncil, Manvi), peer bus for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_*`), structured asks for any MCP client (`waylode_inbox_*`), lane bus, **Send to agent** (live Claude Code or Antigravity session, or a Manvi managed run), 3-layer CSR/ODB collision radar (on demand) + a Claude Code `PreToolUse` edit hook (Claude Code only) | [2. Agent control plane](#2-agent-control-plane) |
| **Pure-ODB Merge Train & `git replay` Stacks** | AIMD batched Land Queue (`merge-tree --stdin`; lands several branches in one atomic update; Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main`; `verify_in_scratch` is on by default in MCP and cannot be turned off for a protected branch), `git replay` stack restacking (on `main`, from the Work view's stack viewer; needs Git 2.53, and linked worktrees have to be clean); no shipped path creates a conflict proposal yet (the CLI and `waylode_land_proposals` list and sweep `refs/gitpulse/proposals/`) | [7. Git client](#7-git-client) |
| **Load & Agent Scheduler** | Terminal and task agent launches refused (not queued; Manvi threads are not checked yet) under memory pressure, swap, compressor or low disk by default, with a human-only **Admit anyway** (two minutes, after a system dialog); heavy cargo/go builds queue for build slots (sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix), one-click idle session parking (Claude Code and Antigravity sessions Waylode launched), pressure relief for running agents (on `main`, not in beta.1), macOS QoS isolation + shared git spawn gate, live host-load strip + APFS CoW caches | [10. Load scheduler](#10-load-scheduler) |
| **Verification-Gated Task Board** | Five-column cross-repo Kanban (up to 2,000 cards per fill), launch-from-card tracking, `waylode_add_task` dup-gated + `expected_revision`, `Done` gated on passed `HEAD` verification | [5. Task board](#5-task-board) |
| **Manvi Guards, Provenance & Native Git GUI** | command gate (eight statuses) (Claude Code; Cursor when you turn it on), `HostScope` fences, person-granted `.git` inode-bound trust, `dc-redact`, best-effort CAS pre-op undo (Claude Code's gated git commands on macOS, and some of Waylode's own operations), opt-in Turn Checkpoints (macOS; toggled in **Settings → Agents → Agent safety and checkpoints** / **Enable turn checkpoints** with in-app list, diff, guarded **Restore**, and `waylode_checkpoint_restore` on `main`, not in beta.1), WAL provenance, persistent `waylode-ptyd` + Browser pane (macOS), `34.51 ms` linear / `22.94 ms` merge-heavy lane solve on 100k synthetic commits (git walk, `57.94 ms` assemble, `28.20 ms` serialize, and `137.45 ms` decode are separate — see [PERFORMANCE.md](PERFORMANCE.md)) | [3. Agent guards](#3-agent-guards-with-manvi) · [7. Git client](#7-git-client)

## 1. One workspace for every project

- **Repository tabs**, up to 1,000 open, with collapsible groups that survive a restart. At most 24
  repositories are watched at once (the rest are parked; the native layer allows 32 watch sessions, and the
  difference is room for evictions), and 24 recent
  repositories are remembered. Source: `MAX_OPEN_TABS`, `WATCH_POOL_SIZE` (24; the native `MAX_WATCHES` is 32) and `MAX_RECENT_REPOS` in the code.
- **Worktree tab stacks**: every checkout of a repository shares one tab, with a switcher.
- **Fleet** (`⌘⇧F`, the grid half of the Fleet and Agents tree, *Whale Pod*): a grid that compares repositories on churn, sync and health. Every cell is a value,
  *not scanned* or *could not read*; totals name what they could not count.
- **Dashboard**: Work → Dashboard shows pull requests, issues, tasks with deadlines, current agents, and local and
  remote branches as cards, each with a count, a bar and up to five rows that expand.
- **Work rows**: the Dashboard's **Work in flight** card shows one row per place work is happening, blocked worktrees first.
- **Boards across repositories**: the global and saved-workspace task boards, from the **Tasks** button
  beside Fleet.
- **Repository logos** on tabs, with a picker, and a file explorer that can dock in the sidebar.

## 2. Agent control plane

- **Launchers**: six (Shell, Claude, Codex, Manvi, Grok, Antigravity) plus a Browser tab (macOS), from the dock.
  Default model and effort are set per launcher in **Settings → Agents**: Claude Code takes model, effort,
  fallback and advisor; Antigravity takes model and effort; Codex and Grok take model; Shell and Manvi take none.
- **Live session detection (session detection in *Whale Pod*)**, including sessions Waylode did not launch (Claude Code, Codex, Antigravity (CLI; the Antigravity IDE is detected on `main`, not in beta.1),
  DevCouncil and Manvi; not Grok). Where there is no process scan, unobservable kinds are disclosed via `UNOBSERVABLE_KINDS` rather than implied empty. The Windows
  code includes a process scan (untested; beta.1 published no Windows build). Sessions are available over MCP as `waylode_sessions`. The Agents plane (`⌘⇧A`) draws the checkouts,
  terminals and task attempts your repositories hold.
- **Agent tree**: parent and child sessions nested, collapsible and filterable.
- **Worktrees for agents (opt-in)**: an agent gets its own worktree when you choose one for a task attempt (or the checkout is busy), from the dock's "Isolated Worktree Agent Split…", or through Claude Code's own worktrees (`claude --worktree`) via Waylode's `WorktreeCreate` / `WorktreeRemove` hooks (beta.1 and `main`; Claude Code only). A plain dock launch runs in the current checkout. In those worktrees: APFS `clonefile` copy-on-write `node_modules`, `.turbo` and `target` caches (macOS; one cloned `target` held 1.8 MB private bytes out of 66 GB logical vs 26.7 GB cold build on Waylode's own repo: a single manual observation on 2026-11-14, not an automated benchmark baseline), `.worktreeinclude`, and the
  DevMap `StackedStore` (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy Tree-sitter `delta.sqlite` overlays) for worktrees Waylode creates for agents, seeded from the main checkout (worktrees made in the Worktrees panel or by `waylode_worktree_create` get their own copy unless zero-copy is turned on) (`waylode_worktree_overlay_sync`; legacy `base_store_ref.json` / `overlay.json` formats are retired and refused). Reading the stacked store is in-process; building the index and the `delta.sqlite` overlays needs the separately installed `devmap` CLI.
- **Agent-to-agent communication (A2A peer bus, *Whale Song*)**: peer registry and mailbox for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs (`waylode_agent_register`, `_peers`, `_send` with a 16 KiB bus cap (a session mailbox keeps up to 6 KiB inline, then a preview and a pointer to the bus copy) and hop limits, `_inbox`, `_wait` with file-watch waits (FSEvents on macOS) up to 45s). Messages arrive in the session without polling for Claude Code and Antigravity sessions Waylode launched (managed runs get them through Manvi); Codex and Cursor sessions get them at hook boundaries (`peer-inbox`, on `main`) and can poll with `waylode_agent_inbox` / `waylode_agent_wait`. Also structured asks for any MCP client (`waylode_inbox_post`, `_read`, `_withdraw`), worktree lane messages (`waylode_worktree_send_message`, `waylode_worktree_inbox`), and **Send to agent** to a live Claude Code or Antigravity session or a Manvi managed run (`0600` flock atomic mailbox + `waylode-hook deliver`).
- **Agent hand-off**: `waylode_kickoff_agent` posts a handoff thread for a `claude`, `agy` or `codex` lane, registers file claims before any edit and moves the card to In progress (skipped when there is no board). With its `spawn` argument it also starts the lane in a Waylode terminal; without `spawn` it starts no agent. `waylode_terminal_*` lets an agent run scoped child terminals and agents inside the app (macOS, Linux and Windows; on Windows it types only into a shell that runs nothing or into an `agy` session, and terminals exist only while the app runs; the headless build on Linux and Windows has none).
- **3-layer collision radar, file claims and the collision guard hook**: Layer 1 declared/observed file and symbol claims (`waylode_worktree_claim` / `_release`), Layer 2 1-hop CSR call-graph semantic conflicts, and Layer 3 ODB `git merge-tree` check of committed work, which agents run on demand (`waylode_worktree_radar`; it does not warn automatically). The Claude Code `PreToolUse` collision hook asks before an edit to a file another worktree has uncommitted changes to, unless DevMap shows the edits touch different symbols or the index is stale (then it only informs). Its shared-checkout claim guard (Claude Code collision hook only; on `main`, not in beta.1): in a shared checkout, another live session's claim from the last 5 minutes asks by default; `enforce` denies even in `bypassPermissions` and `off` is advisory (`shared_checkout_guard`).
- **Why did this fail?** (on `main`, not in a release yet): a button on failed, blocked and cancelled campaign steps, and `waylode_failure_analysis` for agents. It ranks suspects (prompt, tool schema, tool call, memory, model, permission, handoff, statement, code, environment) with their evidence, from fingerprints (keyed digests) and links in the ledger, and for a campaign step from the campaign's own record. It lists what nobody recorded and says when its record is out of date. A suspect is a lead until replays reported with `waylode_replay_outcome` support or refute it; Waylode runs no replays itself.
- **Safer handoffs** (on `main`, not in a release yet): optional limits on a handoff (paths, read-only, an end time) that can only get narrower and end when the work closes or their time runs out (24 hours after the offer unless you say otherwise), checked on file edits in Claude Code, Codex and Cursor where Waylode's edit hook runs, but not on shell commands, on merges or in Antigravity; statements that stay `unverified` until another session checks them, with everything built on a refuted one marked tainted (`waylode_statements`, `waylode_statement_review`); and early notice to agents that wait only for each other (`waylode_wait_graph`). `waylode_watchdog_status` shows stalls and retry loops, read-only. The app shows a handoff's limits in the Agent Inbox; statements and who waits for whom are listed only by the agent tools for now.
- **Follow agent**: a split pane that follows an agent's file edits live.
- **Turn checkpoints** (`refs/gitpulse/turns/`; off by default, on Linux and Windows on `main` only, where the agent's hook writes them itself — toggle **Settings → Agents → Agent safety and checkpoints** or **Enable turn checkpoints** in the Turn checkpoints panel; Claude Code at turn start and end, Antigravity at turn end only, local Manvi threads at both with a switch of their own on `main`; capture and the `waylode_turn_checkpoints` MCP tool, with omissions disclosure, are in beta.1 and `main`; on `main`, the in-app Turn checkpoints panel lists turns, diffs them, and provides a guarded **Restore** button with dirty-tree confirmation and a pre-restore `refs/gitpulse/ops/` undo snapshot, alongside `waylode_checkpoint_restore`), the **ledger** and **provenance** (`waylode_ledger_events`, `waylode_provenance`, `waylode_landed`; provenance is read from transcripts for Claude Code and Codex, partly for Antigravity, and from the reflog only for other agents), and **merge prediction** (*Whale Song*): `waylode_merge_conflicts` works out whether each pair of worktrees on different commits would merge (up to every pair of 128; needs git 2.38+), in a quarantine, listing the pairs that conflict or are unknown and counting the clean ones, and `waylode_landed` reports whether and how a commit reached base (merge, fast-forward, squash, rebase or tree, meaning the content is already present).
- **Crash and reboot recovery** (on `main`, not in beta.1; *Whale Pod*): an app-wide notice lists the agent sessions a crash or reboot cut off, and "Reopen all" relaunches the Claude Code, Codex (macOS only) and Antigravity ones with resume, parents before children.
- **Review gate** (opt-in, off by default, per repository; in beta.1 and on `main`): when turned on for a repository, an agent attempt's commits cannot be merged or cherry-picked until a person records a review in the task's agent panel.
- **Runtime isolation** (on `main`, not in beta.1): **Settings → Agents → Runtime isolation level** offers three postures, weakest to strongest. **Native** is today's trust, command and hook gates, and is not an OS sandbox. **Contained** uses each provider's own sandbox where it has one (Claude Code settings and Bash sandbox, Codex `--sandbox`, Antigravity's terminal `--sandbox`, which restricts commands and not the filesystem or network) and wraps Grok and raw shells in `sandbox-exec` on macOS or `bwrap` on Linux, failing closed when that wrapper is missing. **Container** runs a lane in an ephemeral OCI container or Apple microVM against a one-commit shallow clone, with an egress choice of open, allowlist or offline. Managed Manvi runs refuse to start while Contained or Container is the posture. Manvi chat threads on this computer follow the level: Claude Code and Codex threads use their own sandbox under Contained and are refused under Container; a custom ACP agent runs in Waylode's sandbox under Contained and is refused where Waylode cannot apply the level, including with an egress allowlist. A thread on an SSH host runs there as that host is set up. A signed enterprise floor, when present, will not let a weaker local choice through. Two Container limits are stated in the setting and in [Security](SECURITY.md#terminal--process-isolation): on a default bridge network an allowlist is advisory unless offline is selected, and HTTPS tunnels are not inspected.
- **Notifications**, an attention inbox and a menu-bar status glyph.
- **Managed runs that survive quitting** (hosted `manvi serve`), on Unix.
- **Manvi threads** (on `main`, not in beta.1): structured conversations with Claude Code (local or on your own SSH hosts), Codex or a custom ACP agent (both local, and on your SSH hosts once you turn that on in Settings), with inline approvals, live per-turn changed files (`MaviFileDiff`), explicit `AskUserQuestion` choice cards (unanswered or declined questions are never treated as consent), child terminal tab cards, and cleanup via `cmd_mavi_close_thread_children` on forget. A thread can delegate work or a review to other agents, each in its own worktree with no more permission than its parent, and can be continued with a different agent. After a usage limit a local thread can continue by itself once the limit resets, when you ask on the thread or turn it on in Settings (off by default). An index of the conversations saved for a repository, off by default, finds those started outside Waylode. Threads that the `manvi` program runs are experimental, off by default and untested against a real Manvi. See [Manvi](MANVI_CHAT.md). Manvi's new-thread form can hand off to an Antigravity terminal (local only).
- **MCP server for agents**: 119 tools (106 `waylode_*` — with legacy `gitpulse_*` aliases accepted and `WAYLODE_MCP_EXPOSE_LEGACY=1` to advertise them — and 13 `devmap_*`, or 106 with `WAYLODE_MCP_NO_DEVMAP=1`), 4 prompts and 17 `waylode://`
  resources (15 facets, a manifest and a health document; `gitpulse://` alias). The facets are `insights`, `status`, `collisions`, `elsewhere`, `changes`, `context`, `ledger`, `tasks`, `codeintel` and `campaign`, plus `peers`, `threads`, `handoffs`, `radar` and `blast` for coordinating with other agents. The Git-backed read tools work in any MCP client for repositories you have trusted, that sit in a trusted folder, or that are inert (their own Git setup runs no program; the task board, reads included, still needs trust; `waylode_stack_info` answers for an inert repository; beta.1 answers only repositories you trusted in the desktop app); the MCP server never grants trust, and the MCP binary ships inside the app, with no separate download. beta.1 ships 66 tools, as `gitpulse_*`. The prompts are `waylode_preflight` (the repository's state before an agent starts), `waylode_collision_triage`, `waylode_handoff` and `waylode_session_brief`.
  Plugins: Claude Code (MCP, skills, hooks), Codex (MCP, skills, and on `main` a hooks file that delivers peer messages), Antigravity (MCP, skills and hooks; its plugin registers no `PreToolUse` hook, because Antigravity supports one but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes) and Cursor (manifest, plus on `main` a hooks file that delivers peer messages on `sessionStart` and `postToolUse`). The plugin ships 12 skills: a2a, collisions, commit-and-merge, insights, load, merge-prs, merge-train, parallel-tasks, tasks, terminal, worktrees and wrap-up. merge-train includes a Go `failset` tool that separates failures a batch introduced from ones `main` already had (nextest, vitest, `go test`, pytest, Playwright). See the [agents guide](AGENTS_GUIDE.md). Five of the MCP tools, `waylode_thread_*`, are listed only once delegation by agents is turned on, which is off by default.
- **Agent reads of shells you opened** (opt-in, off by default): `allow_agent_shell_reads` lets MCP callers
  read secret-scrubbed output from your shell sessions in the same trusted repository.

## 3. Agent guards with Manvi

- **Command gate** on each shell command a Claude Code session runs (the Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did; Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin; Grok gets none). Each decision is one of eight
  statuses: `clean` (shown as Allowed), Demoted, Granted, Widened, Degraded, Warned, `denied` (shown as Blocked) or Unchecked
  (`contracts/verdict.schema.json` defines them and the order they are evaluated in).
- **Scope fences**: with a task scope bound, writes into another checkout (`sed -i`, `tee`, `rm`, `mv` and
  similar) are refused.
- **Per-repository trust**: the desktop grants it on macOS, and `waylode-mcp trust <path>` grants it on a headless Linux host (built from source; run by the person in a terminal; `--yes` for a setup script, recorded as scripted; it refuses inside an agent session, which on a same-user host is a speed bump, not a gate). The refusal recognises Claude Code, Codex, Cursor, Gemini CLI, OpenCode 2.x, GitHub Copilot in VS Code and the Copilot CLI, Antigravity, and sessions Waylode launched. OpenCode 1.x, Copilot's cloud agent, Windsurf, Aider and Amp have no marker that is both citable and agent-only, so they are not recognised (as of 2026-11-30). The MCP server never grants it. A repository whose own Git files run no program is inert and needs no approval for Git and the repository read tools (not the task board, which still needs trust); a trusted folder (`waylode-mcp trust --folder <dir>`, or Settings) trusts every repository inside it, and revoking a repository means it always asks.
- **Secret gate** on commits and pushes Waylode makes, and on branches it lands without a checkout (`dc-redact`). A landing is refused for a credential it finds, not for input it could not read. It does not catch an agent's own raw `git commit`, unless you put the same scan in the repository's Git hooks with `waylode-hook install-pre-push --secret-scan`.
- **Pre-operation undo snapshots** (`refs/gitpulse/ops/`) with a compare-and-swap-checked restore, from HEAD moves. For agents they cover Claude Code's gated git commands only, on macOS only, best effort (a command is logged as unsnapshotted if the snapshot deadline is missed). Of Waylode's own operations, force-moving a branch, creating an orphan branch, resolving conflicts in bulk, restacking and restoring a checkpoint take one. Reset, merge, cherry-pick, revert and branch delete do not.
- **Signal Guard** (Claude Code only): refuses a Claude Code agent's `pkill` / `killall` pattern kills that would reach Waylode or an agent session.
- **Stop agents at spend caps** (off by default): **Settings → Agents → Stop agents at these caps** refuses new agent runs and follow-ups, and an agent's commands and file edits, once this repository's estimated spend today reaches the daily cap or one session's reaches the per-session cap. Bypass mode does not waive it, and an unreadable usage record stops agents too. Read-only tools are not held, and an agent without Waylode's hooks is stopped only at a launch or follow-up.
- **Review with AI** (runs only when you press it): on a commit, on a pull request's Files tab and on your uncommitted changes, the model the AI features use reads the diff and lists findings by severity with file and line. A local model runs on the click; Claude is asked about every time, because the diff leaves this computer and uses your credits. The diff is checked for secrets first, files the model was not shown are named, and new files Git does not track are never sent. A finding whose line is not in the diff is shown without one. It is advice: it approves, blocks and posts nothing, and the result is not saved.
- **AI review of agent runs**: the merge review panel of an ended run has **Review with AI** for what the run committed, and a switch, **Review finished runs with AI automatically in this repository** (off by default), that starts one when a run ends in a terminal. Turning it on confirms one model; if the model changes, nothing is sent and the run says to turn it on again. With a cloud model, a reached daily spend cap stops automatic reviews; that is a brake and not a budget, because reviews are not in the usage record the cap reads. Findings never allow or block a merge, answers are kept in memory only, and a failed review is not retried by itself. Runs Manvi hosts are not reviewed automatically.
- **Pull request review by Manvi** (off by default): **Settings → Agents → Review pull requests with Manvi** adds a button to a pull request's Files tab. Each review is confirmed with the model it goes to, needs the pull request fetched, and asks Manvi to stop at $0.50. Before anything leaves this computer Waylode scans the title, the description, the diff and the changed files for secrets, and sends nothing it couldn't scan. Manvi is asked not to run the pull request's code. A finding's place opens the diff at that line while both are of the same commit, and the result says when Manvi reported a weakened review. A review that doesn't finish in time may still have used credits. Its findings are advice reported by Manvi and not independently verified; nothing is approved, posted or merged.
- **Limits**: the command gate, the collision hook and Signal Guard cover Claude Code, and other agents only in part. Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes, and answering "allow" would override your own approvals), so Antigravity runs without the command gate and edit hook; `waylode-hook` there delivers peer messages, session briefs and notifications, and claims each file after an edit so other agents' edit hooks name its holder. The Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did. Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin. Grok gets none, so its shell commands are not gated. Git writes made through Waylode's own MCP tools pass the same gate for any MCP client, and Manvi-managed runs (Claude Code, Codex, Antigravity) ask you to approve actions in the app unless you pick a preapproved permission mode. In Claude Code's `bypassPermissions` mode the command gate, the collision ask and Signal Guard report what they would have refused instead of enforcing it; only the host-load refusal and `enforce`-mode claims still deny. A worktree is not an OS sandbox.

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

![DevMap dependency map as a globe, with main.rs selected and its connections traced](assets/devmap-globe.webp)

![CI:local report running only the one affected test file](assets/ci-local-affected.webp)

## 5. Task board

- Five columns (Backlog, Ready, In progress, Review, Done), swimlanes, WIP limits and filters. Filling a column
  pages in cards until the board holds 2,000, a budget its columns share.
- Cross-repository and saved-workspace boards.
- Quick add, compose from notes, due dates, relations (blocks, depends, related, duplicate) and merging duplicates.
- **Manvi assist**: refine, suggest and field locks.
- **Launch an agent from a card**: model, effort and advisor per launch (where the vendor takes them), in the selected checkout, or in a new worktree when you choose one or that checkout is busy. Each run is a separate tracked attempt; when the agent stops, review it, merge the commit that was verified, or discard it.
- **Verification chips.** `waylode_complete_task(done)` needs a passed Manvi verification for the worktree's
  current head; otherwise the card goes to Review. With no model chosen in Manvi, Waylode asks before the first check.
- **GitHub issue to task** and an archive dock with a Deleted view.
- **Review gate** (opt-in, off by default, per repository; beta.1 and `main`): see section 2.
- **Agents file tasks over MCP**, with duplicate gating, `expected_revision` protection and
  `waylode_import_tasks` to load Markdown task briefs (`tasks/*.md`) and `waylode_merge_tasks` to fold duplicate cards into one.

## 6. Remote and GitHub

- **Pull requests**: view, read the conversation (comments, reviews and inline review comments, a page at a time), comment, tick checklist items, review, reply to and resolve review threads, approve, merge, check out, open as a worktree, create.
- **Issues**, and issue to task.
- **Auto-merge** (off by default, per repository: `"allow_auto_merge": true` in `.gitpulse/pr-gate-policy.json`), behind the same preflight as a merge.
- **Actions**: workflows, runs, dispatch, rerun, cancel and timelines, also from a pull request's checks.
- **Releases** and tag publishing with a preflight.
- **Firebase App Hosting** rollouts.
- **GitHub avatars** on the graph.
- **Dependabot and code-scanning alerts**, in Health.

## 7. Git client

- **Commit graph** with a lane solver, avatars and hover cards. On `local-macos-aarch64`, a synthetic 100,000-row history takes
  `34.51 ms` (linear) or `22.94 ms` (merge-heavy) to lane-solve and `57.94 ms` to assemble (minimum timings; git walk, `28.20 ms` serialize, and `137.45 ms` decode are separate — see [performance notes](PERFORMANCE.md) and the generated table below).

<!-- perf-table:start commit-graph-summary -->
| Host class | Mode | Commit | Bench | Row | min-of-N | Counters |
| --- | --- | --- | --- | --- | ---: | --- |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver linear 100k` | 34.51 ms | connections=99999, merges=0, rows=100000, width=1 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver merge-heavy 100k` | 22.94 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `assemble 100k` | 57.94 ms | connections=108332, rows=100000 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `serialize 100k` | 28.20 ms | payload_bytes=52395766, rows=100000 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `decode 100k` | 137.45 ms | payload_bytes=52395766 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 606.00 ms | rows=100001 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_diff` | `lane_solver linear 100k` | 23.29 ms | connections=99999, merges=0, rows=100000, width=1 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_diff` | `lane_solver merge-heavy 100k` | 19.01 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_window` | `assemble 100k` | 33.58 ms | connections=108332, crossings=0, rows=100000 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_window` | `serialize 100k` | 26.27 ms | payload_bytes=11189204, rows=100000 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_window` | `decode 100k` | 2.15 ms | payload_bytes=11189204 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 536.40 ms | rows=100001 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver linear 100k` | 34.51 ms | connections=99999, merges=0, rows=100000, width=1 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver merge-heavy 100k` | 22.94 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `assemble 100k` | 57.94 ms | connections=108332, rows=100000 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `serialize 100k` | 28.20 ms | payload_bytes=52395766, rows=100000 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `decode 100k` | 137.45 ms | payload_bytes=52395766 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 606.00 ms | rows=100001 |

_Generated by `node scripts/generate-perf-docs.mjs` from `src-tauri/benches/baselines/*.json`. Full methodology, host load, and real-repository / soak harnesses live in [docs/PERFORMANCE.md](PERFORMANCE.md)._
<!-- perf-table:end -->
- **Branch stack tree**: stacked branches as a tree, with `git replay` ODB stack restacking (parent before child, rolled back when a checkout cannot follow), on `main`, from the Work view's stack viewer. It needs Git 2.53. A linked worktree has to be clean; the checkout you work in may have changes to files that the restack does not write.
- **AIMD batched Land Queue / Merge Train**: lands several branches in one atomic update. The engine, the desktop command `cmd_worktree_merge_batch`, the `waylode-worktree land-batch` CLI, and the `waylode_worktree_merge_batch` MCP tool are on `main` (not in beta.1); they use `ObjectQuarantine` `git merge-tree --stdin`, SQLite WAL FIFO tickets and green-ref hooks. With `verify_in_scratch`, the combined candidate is checked out in scratch and the repository's CI steps run against it; a failing or step-less check refuses the landing. The desktop batch merge turns it on. The `waylode_worktree_merge_batch` MCP tool also has it on by default, and it cannot be turned off for a protected branch. In the app, it is the button for the selected branches in the Worktrees panel.
- **Conflict proposals**: the plumbing under `refs/gitpulse/proposals/` (`ProposalSweeper`, `decide_land` safety gating, `cmd_load_conflict_proposal` / `cmd_build_resolved_proposal_tree` / `waylode-worktree proposals`) lists and sweeps proposals, but no shipped path creates one yet.
- **Diff**: split or unified, word diff, hunks grouped by symbol, image diff, stash previews, a History rail, and Shift-click range compare.
- **Hunk and line staging and discarding**, the latter with Undo, a commit composer that drafts the message from a structured brief of the patch, and Apple Intelligence commit drafting on macOS 26 or later.
- **3-way conflict editor**, which leads the Dashboard while a merge is parked.
- **HEAD moves (reflog)** with undo.
- **Cherry-pick, revert, reset, interactive rebase, stash, remotes and submodules.**
- **Undo a discard**: discarding one file (the Diff view, the Explorer, Live Pulse, the shortcut, or a right-click on the file in the sidebar's Changes) saves it in a stash entry first, and the message that follows has **Undo**, which pops that entry. The entry stays in the Stash list after the message is gone and after a restart. Where Git cannot stash the file (it also has staged changes, a merge or a rebase is in progress, there is no commit yet), Waylode says why and asks again before discarding it for good.
- **Add a new file to `.gitignore`**: right-click it in the sidebar's Changes and ignore the file, every file with its extension, or its folder. The rule goes to the `.gitignore` at the top of the checkout. A file that Git already tracks is not offered this, because an ignore rule does nothing to it.
- **Discard several files at once** ("Discard all", "Delete new files"): the files are saved in a stash entry first. The entry holds what Git stores, so with a clean filter that drops content (a notebook output stripper, for one) or with `core.autocrlf`, Apply does not bring back the exact bytes.
- **A file and a folder that changed places stop a stash.** Where Git has a file and a folder that is not empty stands now, or Git has a folder and a file stands now, stashing would delete what is there without saving it. Nothing is stashed, for a selection that includes the place and for the whole working tree, and the message names it: move what is there somewhere else first, or stage and commit the change. A submodule's folder is not such a place. The same check stops discarding a single file, and a pull or merge when your Git settings would stash first (autostash); the settings are left as they are.
- **A checkpoint restore saves what it takes before it takes it.** The undo snapshot it records holds your tracked changes and every untracked file the restore would overwrite, taken by the rule checkpoints are taken by, so undoing the restore brings them back. Forced or not, the restore refuses, and names the file, where the snapshot cannot hold one: an ignored file that differs from the checkpoint's (a `.env` that used to be tracked, for one), a file over the checkpoint's size bounds or flagged by its secret scan, a repository of its own, a file under a `filter` attribute. Move it somewhere else first. It also restores nothing while the index has unmerged files, or while a submodule has uncommitted work and your `submodule.recurse` setting would let the restore reset inside it.
- **A whole-tree stash and a checkpoint restore keep edits hidden by assume-unchanged.** A stash of the whole working tree and a checkpoint restore refuse while a file marked `git update-index --assume-unchanged` differs from Git, and name it. Stashing a selection leaves such a file alone.
- **Submodules**: "Add submodule" clones a URL into a folder and stages it with its `.gitmodules` entry; a URL with a password in it is refused, because that file is committed. "Update from remote" fetches one submodule and checks out the newest commit of the branch it follows, after a second click.
- **Reading a stash**: "Open in Diff" shows an entry in History's Diff with a list of its files, untracked ones included. Each file opens on its own, so one past the size limit of the whole patch can still be read before you apply.
- **Bringing a stash back**: "Restore staged state" makes Apply and Apply & remove bring staged changes back staged. "Create branch" checks out a new branch at the commit the stash was made on and restores it there, for a stash that no longer applies.
- **Clearing the stash list** asks first and saves every stash under `refs/gitpulse/stash-backup/`, from where they can be brought back. A backup stays until you remove it by hand (`git update-ref --no-deref -d <its ref>`, shown beside it), and with it any password that was in a stash. `git push --mirror` sends the backups to the remote as well, with untracked files that were stashed; a push of branches or `--all` does not.
- **Branch and tag cleanup** with tip backups and one-click restore.

## 8. Files and code

- File tree with git status, a virtualized viewer, and editing with compare-and-save.
- **Editor groups** (on `main`, not in beta.1): up to three groups of tabs side by side, and a tab that shows a file's
  uncommitted change. A file open in two groups is one document with one draft.
- **Editing commands** (on `main`, not in beta.1): comment, indent, move, copy, join and delete lines, replace in a file,
  folding, snippets and word suggestions. Suggestions come from the file itself, not from a language server.
- **Language checks** (on `main`, not in beta.1): layout mistakes that a language punishes, marked while you edit, such as a Go
  `{` or `else` on its own line. They cover Go, Python, JavaScript, TypeScript, C, C++, shell, YAML, Makefiles and JSON. They are
  not a linter or a compiler.
- **Margin and overview** (on `main`, not in beta.1): one side of the code can show changes since the last commit or blame, and
  the other side an overview of the whole file. Both can be switched off.
- **File history** (on `main`, not in beta.1): the commits of the open file, followed across renames, with any version shown in
  place.
- Markdown through MarkDev, plus image and hex viewers. On `main`, not in beta.1: tables (CSV, TSV), Jupyter notebooks, a JSON
  tree, the file lists of zip and tar archives, and an asset viewer for audio, video, game files, textures, 3D models, fonts and
  other binaries, with the bytes of all of them one click away.
- **VS Code extensions** (on `main`, not in beta.1): themes, snippets and language settings from a local `.vsix` file.
  **Extension code never runs**, so commands, panels, debuggers and language servers do not work. See
  [Security](SECURITY.md#vs-code-extensions-declared-parts-only).
- **Blame** toggle with a code-age timeline.
- **Open a plain folder** ("Open folder…" on the Welcome screen and in the command palette, or drop it on the window): a folder outside any Git repository opens in the Explorer, with or without a repository open. It is read-only until you choose **Allow editing…** and confirm in a system dialog. That answer covers saving files that already exist in that folder, isn't stored, and ends when Waylode quits. The home folder, temporary and shared folders, and files that belong to a Git repository are refused.
- **Repository-wide content search** (Code → Explorer, the contents toggle in the search field) that reports capped or cancelled results.
  There is no separate chord for it: `⌘F` searches the open file in Code, finds in the conversation in a Manvi pane, and searches commits elsewhere.

## 9. Insights

- **Pulse**: heatmap, rhythm, punch card, code age, DORA, hotspots, knowledge map and period compare.
- **Coverage**: 10 formats parsed (LCOV, Cobertura, Go cover, Istanbul, SimpleCov, JaCoCo, Clover, LLVM JSON from
  `swift test`, Dart VM JSON from `dart test`, ExCoveralls JSON). A
  coverage.py `.coverage` database is detected but not parsed; the panel asks you to export `coverage.xml` or `lcov.info`.
  **Changed files** checks uncommitted edits to tracked files line by line, and a rewritten report is read again by itself.
- **Health**: 13 sections (summary, plan, vulnerabilities, Dependabot, code scanning, secrets, issues,
  outdated packages, packages, code graph, dead code, terminal incidents and host load).
- **Secrets scan** runs in-process; on an explicit Rescan, Kingfisher is an optional second opinion and a checkbox adds the commits already in history.
- **Storage and hygiene**: commit-graph write, a cache inventory and a build cleaner. Two reclaim scopes ship on: build caches in idle linked worktrees, and agent scratch builds. Nothing in either scope is deleted until a person previews the current set with **Inspect saved roots**; a policy saved before that default changed shows the scopes on and still waits for a new preview. The per-directory uncommitted-work veto and stale-worktree removal stay off. See [Repository hygiene](REPOSITORY_HYGIENE.md).

## 10. Load scheduler

- **Memory-pressure governor**: refuses a terminal or task agent launch (it is refused, not queued; starting a Manvi thread is not checked yet) under memory pressure, swap, compressor
  or low disk by default, and says which input; a human-only **Admit anyway** overrides it (it lasts two minutes, after a system dialog). The governor's pressure verdict in the command gate and its load line in the session brief have shipped.
- **Pressure relief** (on `main`, not in beta.1; default on; macOS-tested): on sustained memory pressure it lowers the priority of running agent process trees. If pressure keeps rising it pauses (`SIGSTOP`) the heaviest build subtree of a Waylode-launched session in a trusted repository, and resumes it when memory recovers. **Health → Host load → Memory protection** shows it and lets you pause, resume or end a tree.
- **Load-gate hook** (Claude Code; beta.1 and `main`): refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode), plus a shared spawn budget for git.
- **Build leases**: slots and a queue for heavy builds, a wrapper on the agent's `PATH` (sessions Waylode launched and Claude Code sessions with Waylode's hook; Unix), and the queue
  position on the terminal pill. A leased build turns incremental compilation off by default (`CARGO_INCREMENTAL=0`); **Settings → Agents → Host load** has **Turn incremental compilation off for leased builds**, and turning it off keeps incremental compilation. Nothing is deleted. See [Load governor](LOAD_GOVERNOR.md).
- **Idle memory efficiency** (Settings → Agents): **Balanced** (the default) frees off-screen GPU contexts and repository caches when the window is unfocused or hidden, then hibernates the idle window after 10 minutes while shells and agent sessions stay alive in `waylode-ptyd`. The window is kept while a wave is running in it. **Off** keeps the window resident. **Aggressive** sheds sooner and hibernates under critical memory pressure.
- **Idle agent sessions** are classified and can be parked with one click (Claude Code and Antigravity sessions Waylode launched).
- **Resource profile** that sizes GPU contexts and caches to the machine. Background windows stop their timers instead of polling.
- **Host-load section** in Health, a pressure dot in the status bar, and a strip with CPU, GPU, memory,
  thermal and storage indicators and a live-graph popover.

## 11. Terminal

- A dock beneath every view (`` Ctrl+` ``), per repository and expandable.
- Tabs, **nested splits** (rows and columns, up to 8 panes) and split groups, tab and session search, Find
  and text size.
- Sessions grouped by repository in the session list.
- **Sessions that survive reload and app quit** (`waylode-ptyd`, protocol 6 on `main`, 4 in beta.1), with transcript recovery, hooked/screen permission prompt detection (`needs_input`), and resume, on Unix.
- **Agent child spawn flags & shell-scoped port probe**: `waylode_terminal_spawn` accepts `model`, `mode` (`inspect`/`ask`/`edit`/`auto_review`/`preapproved`), and repo-relative `settings` (claude only) for agent children; dev servers launched through an agent's shell remain visible in port probing while agent CLI listeners stay excluded.
- WebGL rendering, synchronized output and Unicode 11. Command blocks (OSC 133).
- **Browser pane** for dev servers and websites; agents can open local addresses in it, and a setting limits all of it to local addresses (macOS).
- Select-to-copy, OSC 52, "Copy last command output", "Insert into new split shell", launcher icons and per-tab counts.
- Status-bar terminal pill and a shortcut guide.

![Dock split into three terminals](assets/terminal-splits.webp)

## 12. Customization

Customizations are at the heart of Waylode, adapting the workspace from a full multi-agent command center to a pure Git client or a distraction-free minimal setup—with more customization features coming soon. See [Customization & workspace modes](CUSTOMIZATION.md) and [macOS appearance](MACOS_APPEARANCE.md).

- **Workspace modes (presets) & Profiles (`Settings → Profiles & Sync`, on `main`, not in beta.1)**:
  - **Full Agentic**: every view, surface (**Fleet**, **Tasks**, **Agents**), Manvi chat, DevMap, Manvi policy, and live background worker enabled.
  - **Pure Git** (Git client mode): worktrees, commits, diffs, and Insights pulse without agent planes (Manvi and Agents surface disabled) or AI policy chrome.
  - **Minimal**: distraction-free Code Explorer and History graph with a **minimal** status bar and background fetch paused (Manvi, Insights, Fleet, Agents, CI watch, and Code map live refresh disabled).
  - Plus **Zen mode**, a status bar that is full, minimal, or hidden, and portable UI profile and tool-settings export/import.
- **Themes & brand identity**: 21 theme presets on `main` (17 in beta.1; the 4 Cobalt **Way-Arc** brand presets — *Waylode Cobalt*, *Waylode Lodestar*, *VBCR Oxblood*, *Waylode Gilded* — are on `main`, not in beta.1), a My themes shelf (24), and `waylode-theme/1` / `gitpulse-theme/1` import and export; 3 brand logo styles (*Way-Arc*, *Folded Ribbon*, *Lode Compass*) and 4 brand logo palettes (*Cobalt*, *Lodestar*, *Oxblood*, *Gilded*), on `main`, not in beta.1.
- **Wallpapers, material & typography**: 11 built-in wallpapers plus your own image, glass appearance, opt-in Liquid Glass (macOS 26+), opt-in 120 Hz, opt-in wallpaper motion, custom UI/mono fonts, density, accents, and corner radius scale.
- **Views, Features & Mods** (on `main`, not in beta.1): **Views** (which views the header lists; a hidden view stays in the command palette), **Features** (turns views, sections, surfaces, interface elements and background work off, and closes every door to them), and **Mods** (declarative `waylode-mod/1` mods: scoped CSS, palette commands and status-bar, title-bar and sidebar slots; a mod stays off until you enable the card you are looking at, and **Help → Enable Safe Mode (Disable Mods)** turns every mod off).
- **Command palette** opened with `⌘K`. Just type to search commands, files, branches, commits, symbols and text in files together (on `main`), or use a prefix for one kind: `>` commands, `/` files, `"` text, `%` repositories, `#` commits, `@` branches, `:` symbols, `::` workspace, `?` help. `~` is a suffix on `::` queries, not a mode. It repairs misspellings, opens `file.ts:42` at the line, and ranks files natively; see [Command palette](COMMAND_PALETTE.md).
- **Custom keybindings** (on `main`, not in beta.1): the keyboard-shortcuts window lists the chords and lets you click one to record a replacement. **Reset all** clears the overrides. Internationalization is not in the app.
- **9-step Interactive Walkthrough** (on `main`; beta.1 has a 6-step walkthrough) (**Help → Guided Walkthrough…** or **Settings → Appearance → Guided walkthrough**): opens on first launch with clickable chapter pills (*Welcome*, *Repository & Trust*, *Five Views & 11 Lenses*, *Workspace — Fleet/Agents/Terminal Dock*, *Shared Task Board*, *Connect Agents & Optional Tools*, *Privacy & Permissions*, *Command Palette & Power Tips*, *Ready Checklist*), live spotlight targets, `gitpulse.product-tour.v1` persistence, and **Help → Set Up Optional Tools**. See [Onboarding & permissions](ONBOARDING.md).

## 13. Platform

- **Hand-tested on macOS only.** beta.1 shipped macOS only (dmg, app.tar.gz and SHA256SUMS). beta.2, not yet published, has five targets
  (macOS on Apple silicon, Linux x64 and arm64, Windows x64 and arm64); Windows has had one scripted run on Windows 11 x64 and Linux none by hand.
  From beta.2, the macOS app, DMG and `.pkg` are Developer ID signed and notarized (beta.1 is ad-hoc signed); the macOS programs in the `waylode-cli-*` and `waylode-suite-*` archives are not Developer ID signed, and Windows builds are unsigned.
- The Windows code includes a process scan (untested). Where a platform has no scan, some live agent sessions show as unknown rather than zero.
- Six core binaries: `waylode`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`, `wayloded` and `waylode-rustc` (the compiler cache of agent terminals), with legacy `gitpulse*` compatibility links. `waylode-worktree` is built from source in `crates/waylode-worktree` and is not in release builds; it is the Land Queue's CLI.
- **Privacy & Permissions panel** (**Help → Privacy & Permissions…** or **Settings → Privacy & Permissions**): live App Bundle & App Translocation diagnostic, Developer ID vs. ad-hoc TCC persistence guidance, macOS permissions table with System Settings deep links (asks for no macOS permissions at launch), Trusted Repositories management & revocation (`.git` path, inode, and birth-time bound), and Capabilities Waylode does not request (never requests Camera, Microphone, Screen Recording, Accessibility, or Contacts/Calendar/Photos). See [Onboarding & permissions](ONBOARDING.md).
- **Keep Awake** (on `main`, not in beta.1; macOS only): **Settings → Keep Awake** holds the Mac awake for a chosen duration, optionally while agents are running, and can keep the screen on. Lid-closed sleep prevention is a separate, person-installed sudoers rule for four exact `pmset` commands; Waylode does not ask for or store an admin password. Battery and thermal floors end the session, a per-user LaunchAgent restores power settings if the app exits mid-session, and a foreign `SleepDisabled` is left alone. The MCP tools `waylode_awake_status` and `waylode_awake_session` stay refused until `"mcp": {"awake": true}` is set in `tools.json`, which starts off. Other hosts see that Keep Awake is macOS-only. See [Security](SECURITY.md#macos-keep-awake--lid-closed-power-boundary).
- **Lappi** (Settings → Agents; both switches off): when a staged change has no clear commit type, **Ask Lappi on ambiguous commit types** sends that staged diff to a local Lappi process on this computer over a local socket, and the answer can only pre-select the type in the draft you still edit. That is separate from AI commit-message generation, which has its own consent. **Record Lappi caller data** keeps local counts of ambiguous drafts and the type you committed, never the patch or the message, and uploads nothing.
- **Logs** (on `main`, not in beta.1): plain-text logs kept for 7 days, rotated around 2 MB or at the UTC day, with credentials redacted before a line is written. **Diagnostics → Log files** shows the folder, its size and the last cleanup, and opens it. See [Logs](LOGS.md).
- Local-first: repository and task state stay on your machine, with no analytics dependency added (full network audit pending). Git remotes, GitHub, release checks you opt
  into and configured agent providers use the network; see [Security](SECURITY.md).

## Coming

These are not in the app today.

- Two-way GitHub issue sync with an opt-in, confirmed outbox (the Rust host coordinator is isolated behind the opt-in `github-sync` Cargo feature and not compiled into default builds yet).
- A cross-repository execution queue and DAG task planning.
- Notifications on Windows and Linux, and CI and due-date reminders.
- Browser pane element-to-source mapping, then a Chromium driver.
- Expanded customization: additional mod extension points, workspace modes, and layout presets.
- Internationalization.
- "Ask Manvi to organise the board".
- Posting `devcouncil verify` results to GitHub.
- Published Windows and Linux builds and test passes, so each can move from "configured in CI" to "tested". Code-signed Windows builds.

## Waylode Primary (free) & Waylode Labs

**Waylode Primary** (`MIT OR Apache-2.0`, public `bharathvbcr/GitPulse`) is free with zero sign-in: all local ADE features, local DevCouncil (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, public OSS PR Gate), local Manvi (harness, policy enforcement, an Anthropic spend cap with `manvi budget`), local MarkDev, and BYOK model keys. Beta.1 has no remote execution. On `main`, Manvi chat (Claude Code conversations) can run on your SSH hosts, and you can also start Claude Code or Codex on an SSH host you own (**Fleet → SSH Runners & Cloud VMs**, from a Unix machine). A host that always asks for a password, a code or a browser sign-in can be added without a check, after a dialog that names it, and **Sign in…** on its row opens ssh in a terminal tab so you can answer; Waylode's own calls then reuse that connection for up to 10 minutes after its last use (longer while a session on that host is open, which keeps using it) or until you choose **End sign-in**, and nothing starts on the host until a probe passes. There is still no remote approval in this build (`wayloded --relay` exits with an error). The AWS option in that panel needs a `gitpulse-cloud` helper that is not in this repository. Issues can be imported as tasks from Linear and Jira (`main`, one way). A secrets vault and Trello import are planned for the free tier and are not in this release.

### Waylode Labs (Hosted Cloud & Team Collaboration)

> **Status:** Currently in active development and testing—rollout may take a while, and plans, tiers, and features are subject to change.

**Waylode Labs** is the optional, signed-in hosted tier (*Labs Geek*, *Labs Geek Squad*, and *Enterprise*) served by the separate `gitpulse-relay` and `GitPulse-labs` repositories (see [Waylode Labs](LABS.md) and [Edition boundary spec](../specs/003-primary-and-labs-editions/spec.md)). Primary stays 100% offline with zero telemetry unless you explicitly sign in and enable Labs:

- **DevMap on Cloud:** cloud-backed DevMap AST/CSR index caching on Cloudflare R2 for fast cross-machine warm-up and cross-repo **Team Blast** impact queries.
- **Team Collaboration:** shared **Spaces** with live teammate and agent presence, cross-machine **Space Radar** collision detection, **Task Sharing** (up to 5 recipients on *Labs Geek*, team-wide on *Labs Geek Squad*, plus a free signed-in receiving inbox), **Cloud A2A** agent coordination across machines, **Team Spend Rollups**, and a **Team Kill Switch**.
- **Device Sync & Mobile Steering:** end-to-end encrypted cross-device sync for settings, MarkDev vaults, and agent configs, plus away-from-desk **Mobile / Web Steering** through the hosted relay, which the open-source build does not include.
- **Private PR Gates & Enterprise Governance:** hosted DevCouncil PR Gate on private repositories, Ed25519 org-signed Manvi policy bundles, SIEM/SOC 2 audit export, OIDC/SCIM provisioning, bring-your-own-cloud/air-gapped relay, and signed MDM builds.
- **Safety boundary:** end-to-end encrypted capabilities (device sync, Space Radar, live team presence, Team Blast, Cloud A2A, and the team kill switch) fail closed in the host behind an external cryptographic-audit gate until reviewed.
