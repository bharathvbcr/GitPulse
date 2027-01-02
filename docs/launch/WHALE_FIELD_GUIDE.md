# Whale field guide

[Why Waylode](../WHY_WAYLODE.md) · [Features](../FEATURES.md) · [Migrating from Conductor](MIGRATING_FROM_CONDUCTOR.md)

The launch plan, Show HN kit and social posts mentioned below are local-only files (untracked on 2026-11-28).

This guide owns two things for launch copy: the **"Whale" nickname** and the **Whale feature names**, and the **claims
we can still make** about what Waylode does that other agentic development environments (ADEs) do not. It replaces
the scattered rules in the launch files. Where another file disagrees, this one wins, then that file gets fixed.

Research date: **2026-11-28**. Re-audited 2026-11-28 against `03c546fdc` and `v0.2.0-beta.1`. Waylode code references are to `main`
(code identical to `33c6e0862`), checked by hand against `03c546fdc`; beta availability is checked against the
`v0.2.0-beta.1` tag, which still ships as `GitPulse.app` with `gitpulse-*` binaries and tools.

---

## 1. The nickname

**Waylode is the product name and the trademark. "Whale" is what people call it out loud.** It is a nickname, not a
rebrand: nothing is renamed, nothing is registered, and the logo stays the Cobalt Way-Arc mark.

Why it exists: "Waylode" is new, and people stumble on it in speech ("Way-load? Way-lode?"). "Whale" sounds close,
is one syllable, and is easy to remember.

**Rules**

| Do | Don't |
|---|---|
| First mention in a piece: **Waylode** (also called **"Whale"**) | Lead with "Whale" or write "Whale (Waylode)" |
| Use "Whale" in speech, video narration, talks, podcasts, casual replies | Put "Whale" in the logo, app name, bundle id, domain, binary or package names |
| Write "say *Whale*" as a pronunciation aid | Draw a whale mascot (proposed; owner to confirm. Docker's Moby is the whale developers already know) |
| Use feature nicknames **after** the canonical name: "DevMap code graph (*Whale Sonic*)" | Use a feature nickname alone, without the canonical name, in docs |
| Keep nicknames *italic* in docs | Treat a nickname as a trademark claim (™) |
| In body text, put the canonical name first: "DevMap code graph (*Whale Sonic*)" | Write "*Whale Sonic* shows..." in a sentence |
| Use the label form `*Whale Sonic* · DevMap` **only** in headings, table row labels and feature cards | Use the label form inside running text |

**Known "Whale" names in software, and why the nickname stays spoken only:**
- Naver's **Whale** web browser.
- Docker's whale logo.
- **Whale**, a Singapore workplace-software company (meetwhale.ai / whale.sg) whose products include **Echo** and **Harbor**.
- A **Whale Echo** AI note-taker app, sold by Whale Tech Pte. Ltd. (possibly the same company; not established).

None of these stops a spoken nickname. All of them are reasons never to promote "Whale" to a product name.

**Pronunciation line** for the website footer, video description and README:

> Waylode is pronounced *WAY-lode*. It is also called **Whale**.

---

## 2. The pod: Whale feature names

Every name passes one test: **a listener can guess the feature from what the whale does.** Each name stands for a
canonical feature that already exists. It never stands for a new product.

### Core three (already in the narration, README and launch kit: keep as is)

| Nickname | Canonical feature | Why the whale fits | One-line pitch |
|---|---|---|---|
| *Whale Sonic* | **DevMap code graph**: navigation (search, explore, trace, neighbours), blast radius, affected tests, regression suspects, dead symbols | Whales find their way by sound. Sonic is echolocation for your codebase. | "Agents see what a change touches before they make it." |
| *Whale Song* | **A2A Peer Bus** for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs, plus structured asks, the collision radar and file claims, merge prediction (`waylode_merge_conflicts`, each pair of worktrees on different commits, up to every pair of 128; needs git 2.38+), the kickoff handoff (`waylode_kickoff_agent`: it posts a handoff thread, registers claims and moves the card, skipped when there is no board; with its `spawn` argument it also starts the lane in a Waylode terminal, macOS only; without `spawn` it starts no agent) and `waylode_landed` (whether and how a commit reached base) | Whales talk to each other across distance. | "Agents from different vendors talk to each other instead of overwriting each other." |
| *Whale Pod* | **Fleet & Agents tree**, with live detection of Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil, Manvi and Cursor sessions Waylode did not launch (not Grok), plus crash/reboot recovery: an app-wide notice lists the sessions a crash cut off and "Reopen all" relaunches the Claude Code and Antigravity ones with resume, parents first (on `main`, not in beta.1) | A pod is the group that travels together. | "The agents we can detect, every worktree, every repository, in one view." |

### Proposed additions (owner to approve or veto)

| Nickname | Canonical feature | Why the whale fits | One-line pitch |
|---|---|---|---|
| *Whale Tide* | **Host-Load Governor**: launch admission for terminal and task agents, not Manvi threads (refused, not queued, on memory pressure, swap, compressor or low disk), build slot leases, idle-session parking (Claude Code and Antigravity sessions Waylode launched), and **pressure relief** (on `main`, not in beta.1; default on): on sustained memory pressure it lowers the priority of agent process trees, then slows and finally pauses (`SIGSTOP`) the heaviest build subtree of a Waylode-launched session in a trusted repo, resuming it when memory recovers | The tide decides how much water comes in. | "Work comes in at the rate your laptop can take." |
| *Whale Migration* | **Land Queue merge train**: AIMD batching (engine, `waylode-worktree land-batch` CLI, and `waylode_worktree_merge_batch` MCP tool and the Worktrees panel on `main`), `git replay` stack restacking (on `main`), ODB conflict proposals (the CLI and `waylode_land_proposals` list and sweep them; no shipped path creates one yet) | Whales migrate in groups and arrive together. | "Finished branches travel together and land in one atomic update." |
| *Whale Baleen* | **Manvi guards** (command gate and Signal Guard: Claude Code only), person-granted repository trust, the `dc-redact` secret gate on commits and pushes Waylode makes, undo snapshots, and the **review gate** (opt-in, off by default, per repository: when on, an agent attempt's commits cannot be merged or cherry-picked until a person records a review; in beta.1 and `main`) | Baleen filters what the whale takes in. Water passes, the harmful parts stay out. | "In Claude Code, commands are filtered before they run." |
| *Whale Bubble Net* | **Task board**: agents file follow-up tasks; `done` waits for passed verification; each task run is an attempt in its own worktree (review it, merge the verified commit, or discard it); `waylode_import_tasks` loads Markdown briefs and `waylode_merge_tasks` folds duplicates | Humpbacks hunt together by blowing a ring of bubbles that herds the catch into one place. | "People and agents herd the work onto one board, and nothing is done until it is verified." |
| *Whale Wake* (optional) | **Ledger, provenance and turn checkpoints** (opt-in via **Settings → Agents → Agent safety and checkpoints** or **Enable turn checkpoints** in the Turn checkpoints panel; Linux and Windows on `main` only; Claude Code at turn start and end, Antigravity at turn end only). Capture and `waylode_turn_checkpoints` are in beta.1; on `main`, the in-app panel adds list, diff, and a guarded **Restore** button (with dirty-tree confirmation and a pre-restore `refs/gitpulse/ops/` undo snapshot), alongside `waylode_checkpoint_restore` | A wake is the trail a whale leaves behind. | "The trail every agent leaves: what changed and why, with guarded checkpoint restore and undo snapshots." |

### Considered and rejected

| Name | Why not |
|---|---|
| *Whale Echo* (collision radar) | Already a shipping product name (the Whale Echo AI note-taker), and a "Whale" company sells an "Echo" product. The radar stays under *Whale Song*. |
| *Whale Sonar* | SonarQube / SonarSource own "Sonar" for developers. |
| *Whale Splash* (blast radius) | Splits *Whale Sonic*. Blast radius stays under Sonic, as the launch copy already says. |
| *Whale Breach* | "Breach" reads as a security incident, in a product that sells guards. |

### Names to screen before adopting a proposed one

- *Whale Tide*: **Tide** is an older Rust web framework (`http-rs/tide`). The risk is low for a spoken nickname, but say "Whale Tide", never "Tide" alone.
- *Whale Migration*: developers also say "migration" for schema changes. Always pair it with "merge train" on first use.
- *Whale Baleen*: small text-processing projects use "Baleen" (`dstl/baleen`). No developer-tool conflict found.

**Rule of use.** The core three can appear in headlines. The proposed names appear only on feature pages, in
narration and in talks, once per piece, in parentheses after the canonical name. Never put more than three Whale
names in one paragraph.

---

## 3. What Waylode does that the others do not (re-checked 2026-11-28)

The 2026-11-27 copy said several capabilities were "not found in the 18 products we checked". The 2026-11-28 pass
added the code-index tools, coordination tools and merge queues listed in §5, and several of those claims no longer
hold as worded. Here is what still holds, worded so it stays true.

### Claims that hold

Claims 1 to 5 and 7 hold as worded. Claim 6 does not, so it has its own subsection below claim 5.

1. **One code graph shared by the worktrees Waylode creates for agents, with each worktree's changes layered on top** (*Whale Sonic*).
   - **How it works:** a sealed, read-only base index is shared through `stack_lease.json`. Each worktree adds a lazy Tree-sitter overlay of everything that differs from the base: branch commits plus uncommitted and untracked files ([worktree_overlay.rs:8](../../src-tauri/src/codeintel/worktree_overlay.rs)).
   - **Scope:** reads are in-process; building the index and the `delta.sqlite` overlays needs the separately installed `devmap` CLI. This covers agent-launched worktrees and Claude Code's `WorktreeCreate` hook (Claude Code only; beta.1 and `main`). Worktrees made in the Worktrees panel or by `waylode_worktree_create` get their own full copy unless zero-copy is turned on.
   - **Closest found:** codebase-memory-mcp maps a worktree's uncommitted changes, but indexes linked worktrees as *separate projects* with no shared base. CodeGraph treats a worktree that resolves the main checkout's index as a hazard and warns about it. No vendor ADE documents index sharing across worktrees.
   - **Say:** "We found no other tool that layers each agent's uncommitted edits over one shared code index."
2. **Collision warnings that look past file names** (*Whale Song*). Layer 2 checks 1-hop callers and callees in the call graph; see the tests `radar_detects_cross_file_1hop_caller_callee_collision_over_zero_copy_csr` and `radar_is_strictly_read_only_and_detects_live_1hop_csr_without_writing_overlays` in `src-tauri/src/engine/agent_bus.rs`. Layer 3 runs a quarantined `git merge-tree`. Layer 1 is file and symbol claims.
   - **Closest found:**
     - MCP Agent Mail: advisory glob reservations and a pre-commit hook. It matches file paths only.
     - Claude Code Agent Teams: the docs say two teammates editing one file overwrite each other.
     - Sculptor: flags merge conflicts but does not say how.
   - **How agents use it:** they run the radar on demand (`waylode_worktree_radar`); it does not warn automatically. Layer 3 sees committed work only (ODB budget 15 s inside the 25 s radar). The `PreToolUse` hook (Claude Code only) does not call the radar. It asks before an edit to a file another worktree has uncommitted changes to, unless DevMap shows the edits touch different symbols or the index is stale (then it only informs). On `main` (not beta.1), the same Claude Code collision hook also guards a shared checkout: a claim from another live session in the last 5 minutes asks by default, `enforce` denies even in `bypassPermissions`, and `off` is advisory. The sparse-cone limits (outbound walk, at most 3 hops and 256 files) belong to worktree creation, not to the radar.
   - **Say:** "The only collision check we found that looks at the call graph, not just the file name."
3. **Agent work is not `done` until it is verified, built in** (*Whale Bubble Net*).
   - **How it works:** an agent's `done` is held in Review until verification passes on the worktree's current `HEAD` ([intake.rs:1966](../../src-tauri/src/workbench/intake.rs)). `waylode_add_task` is duplicate-gated and revision-checked.
   - **Closest found:**
     - Agents filing tasks is **not** unique. The Vibe Kanban MCP server gives agents tools for issues and workspaces (the issue tools need a self-hosted Vibe Kanban cloud), and Beads is an issue tracker built for agents.
     - Claude Code's `TaskCompleted` hook can block completion if you write the hook yourself.
     - Vibe Kanban's maker, bloop, shut down on 2026-04-10, and the project is now community-maintained (its notice).
   - **Say:** "Agents add to the same board you work from, and they cannot mark work done on an unverified commit."
4. **Local batch landing for agent branches, before anything is pushed** (*Whale Migration*).
   - **How it works:** AIMD-sized batches are trial-merged through `git merge-tree --stdin` in an object quarantine ([land_queue.rs:1466](../../src-tauri/src/engine/land_queue.rs)). Nothing in the batch path verifies each branch, and `verify_in_scratch` is on by default in MCP and cannot be turned off for a protected branch. The engine, the desktop command `cmd_worktree_merge_batch`, the `waylode-worktree land-batch` CLI, and the `waylode_worktree_merge_batch` MCP tool are on `main`, not in beta.1, and so is the button in the Worktrees panel. The same area covers `git replay` stack restacking (on `main`, from the Work view's stack viewer) and ODB conflict proposals ([land_proposals.rs:1419](../../src-tauri/src/engine/land_proposals.rs)); the CLI and `waylode_land_proposals` list and sweep `refs/gitpulse/proposals/`, but no shipped path creates a proposal yet.
   - **Closest found:**
     - Hosted merge queues already batch PRs **and test the combined batch** on the server after push: GitHub's merge queue, Graphite's stack-aware queue, and Mergify. Waylode does not re-test the batch, so it complements them rather than replacing them.
     - Copilot Agent HQ offers one-click conflict resolution.
     - None of the agent workspaces checked lands agent worktrees locally.
   - **Say (Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main`):** "Land several agent branches on your machine in one atomic update, trial-merged together, before you push."
5. **Admission control before launch, not cleanup after** (*Whale Tide*).
   - **How it works:** by default Waylode refuses (does not queue) a terminal or task agent launch (Manvi threads are not checked yet) on memory pressure, swap, compressor or low disk, says why, and offers a human-only **Admit anyway** (it lasts two minutes, after a system dialog). Heavy builds queue for slots (the lease wrapper is on `PATH` in sessions Waylode launched and in Claude Code sessions with Waylode's hook; Unix). A Claude Code load-gate hook also refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode) (beta.1 and `main`). On `main` (not beta.1), pressure relief also lowers the priority of running agent trees and pauses the heaviest build subtree of a Waylode-launched session when pressure keeps rising.
   - **Closest found:** Claude Code's supervisor stops *idle* sessions when memory stays low. That reacts after the fact. Codex caps threads (`agents.max_concurrent_threads_per_session`) and Jules uses plan caps. Conductor has a resource-usage inspector, and its v0.96.0 changelog shows it already gates starting subagents and new chats on memory pressure. Documented admission control with a human override was not found.
   - **Say:** "Waylode decides whether your laptop can take another agent before it starts one."

### Claim 6: moved out of "claims that hold"

6. **Detecting agents it did not launch is shared, not unique** (*Whale Pod*). This moved out of "claims that hold" in the second audit and is kept here so the numbering stays stable.
   - **How it works:** Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil, Manvi and Cursor sessions are found by process scan and registry. Grok sessions are not detected.
   - **Also does it:** GitKraken Desktop's Agents view (help page dated November 2026) shows sessions started outside it, for Claude Code, Codex CLI, Copilot CLI, Cursor CLI, Gemini CLI and OpenCode. Claude Code's Agent View lists its background sessions, and its `/list-agents` lists live sessions that bind an inbox socket (not bare-mode sessions). Warp runs CLI agents inside its own terminal (◐).
   - **Say (as a feature, not a first):** "Waylode sees the Claude Code, Codex, Antigravity, DevCouncil and Manvi sessions you started in a terminal, not just the ones it launched."

### Claims that hold, continued

7. **Regression suspects and confidence-tiered dead code** (*Whale Sonic*). These are a walk over the symptom's dependency cone plus line blame ([suspects.rs:193](../../src-tauri/src/codeintel/suspects.rs)), and dead symbols at 0.9 (act on it) versus 0.4 (unconfirmed); the 0.9 tier covers Go, Rust and TS/TSX only, and other languages cap at 0.4. No "which recent change likely caused this failure" feature was found in any product checked.

### Claims to drop or narrow

| Old claim (2026-11-27 copy) | What we found | Replace with |
|---|---|---|
| A cross-vendor A2A bus was "not found in the 18 products" | **MCP Agent Mail** (MIT licence with a rider restricting OpenAI and Anthropic) offers a mailbox across Claude Code, Codex CLI, Gemini CLI and Copilot CLI | "Cross-vendor messaging **built into the workspace that also sees the sessions, worktrees and tasks**" — a feature, not a first |
| AST blast radius with affected tests was "not found" | **codebase-memory-mcp** (`detect_changes`; experimental C/C++ test selection) and **CodeGraph** (`codegraph_impact` as an opt-in MCP tool; `codegraph affected` on the CLI) cover parts of this locally | "No major ADE we checked documents blast radius plus affected tests for its agents (Cursor, Windsurf, Copilot, Claude Code, Kiro, JetBrains, Sourcegraph). Open-source MCP servers do. Waylode builds it into the workspace, over a stacked index." |
| A "3-layer cross-agent file collision warning" was "not found" | Agent Mail has file reservations plus a commit hook | Claim 2 above: the call-graph layer is what we did not find |
| Claude Code: load-aware scheduling ❌ | Its supervisor stops idle sessions when memory stays low | ◐ "reactive: stops idle sessions under low memory" |
| Claude Code: unlaunched detection ◐ "background sessions only" | Agent View lists its background sessions (interactive ones appear once backgrounded). `/list-agents` lists live local Claude Code sessions that bind an inbox socket, so not bare-mode sessions (v2.1.224+; v2.1.234+ on native Windows); those versions and "not bare mode" come from the cross-session messaging page, not Agent View | ◐ "Agent View lists its background sessions; `/list-agents` lists its live sessions (not bare mode)" |
| Waylode is unusual in detecting agents it did not launch | GitKraken Desktop shows outside-started sessions for six vendors | Claim 6 above: a feature, not a first |
| Land queue "verified in a CoW scratch checkout" by default | `verify_in_scratch` is optional (off by default in `waylode_worktree_merge_batch`) | Claim 4 above: Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main` |
| "Verified batch" / "each branch verified before submit" | Nothing in the batch path verifies each branch, and `verify_in_scratch` is opt-in in MCP | "Lands several branches in one atomic update (Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main`)" |
| ODB conflict proposals "stored" for unclean merges | No shipped path creates one; the CLI only lists and sweeps `refs/gitpulse/proposals/` | Drop it, or "no shipped path creates one yet" |
| `PreToolUse` hook "enforces" the 3-layer radar | The hook does not call the radar; it asks on same-file uncommitted overlap unless DevMap shows different symbols, and another live session's claim asks by default (`enforce` denies, `off` is advisory) | Claim 2 above: radar on demand, hook asks |
| Governor "admits, queues or sheds" launches, "on memory pressure only" | Launches are refused (not queued) on memory pressure, swap, compressor or low disk, with a human-only **Admit anyway**; only cargo/go builds queue | Whale Tide card and claim 5 wording |
| Conductor: "single-vendor teams cannot talk across providers" / "cross-vendor messaging is a Waylode first" | Conductor v0.95.0 (2026-11-16): Claude Code, Codex, Cursor or OpenCode agents start and message other agents' chats; Conductor MCP (v0.82.0, 2026-08-20) | "Cross-vendor messaging **built into the workspace that also sees the sessions, worktrees and tasks**": a feature, not a first. Never "only Waylode" for cross-vendor A2A or for an MCP server |
| "Each agent gets a policy guard" / "every agent shell command is gated" | The `PreToolUse` command gate (Manvi's command gate (eight statuses in Waylode)), the collision hook and Signal Guard are **Claude Code only**. Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes, so it runs without Waylode's command gate and edit hook); the Codex plugin names Waylode's shared hooks file (on `main`, `.codex-plugin` loads `./hooks/hooks.json`), which delivers peer messages (`peer-inbox`); Grok and Cursor get none. Git writes through Waylode's MCP tools are gated for any client, and Manvi-managed runs ask for approval in the app unless a preapproved mode is chosen; in Claude Code's `bypassPermissions` mode the hooks report instead of refusing (the load refusal and `enforce` claims still deny) | Name Claude Code as the one vendor with the shell-command hooks; never name only Antigravity as unguarded |
| "Every vendor" / "every live session" detected | Detected: Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil, Manvi, Cursor. Not Grok | List the six |
| A2A "delivered live" to every peer | Live delivery is for Claude Code and Antigravity sessions Waylode launched (the delivery hook leaves sessions it did not launch); managed runs get messages through Manvi; on `main`, Codex and Cursor sessions get them at hook boundaries (`peer-inbox`: `.codex-plugin` loads `./hooks/hooks.json`; `hooks/cursor-hooks.json` runs it on `sessionStart` and `postToolUse`) and can poll `waylode_agent_inbox` / `waylode_agent_wait` (file-watch waits, FSEvents on macOS, up to 45 s) | Wording in the Whale Song card |
| "Send to agent" reaches any agent | A live Claude Code or Antigravity session, or a Manvi managed run | Name those |
| Secret gate "checks agent commits" | `dc-redact` checks the commits **and pushes** Waylode makes, not an agent's own raw `git commit` | Say that |
| Signal Guard "agents cannot kill Waylode" | It refuses Claude Code agents' `pkill`/`killall` pattern kills that would reach Waylode or an agent session | Say that |
| Turn checkpoints "enabled by default" / "available in beta.1 UI" | Opt-in via **Settings → Agents → Agent safety and checkpoints** or **Enable turn checkpoints** in the Turn checkpoints panel; Linux and Windows on `main` only; Claude Code at turn start and end, Antigravity at turn end only. Capture and `waylode_turn_checkpoints` are in beta.1; on `main`, the in-app panel adds list, diff, and a guarded **Restore** button (with pre-restore undo snapshot), alongside `waylode_checkpoint_restore` | Whale Wake row |
| Connect wires up every agent | **Settings → Agents → Connect your agent** covers Claude Code and Codex. Antigravity gets the plugin synced automatically (when session alerts' configure-agents option is on; Unix). Cursor is not registered | Say that |
| StackedStore "new on `main`" / "every worktree" | Shipped in `v0.2.0-beta.1`; covers the worktrees Waylode creates for agents (MCP default is a copy) | Claim 1 wording |
| 77 or 87 MCP tools; "330+" native commands | 113 tools on `main` (100 `waylode_*` + 13 `devmap_*`); beta.1 ships 66 as `gitpulse_*`; 4 prompts, 17 resources (15 facets, a manifest and a health document); 658 native commands at `HEAD`. 77 and 87 are working-tree only | Use 113 on `main` (66 in beta.1) and 658 |
| Beta installs as `Waylode.app` with `waylode-mcp` | `v0.2.0-beta.1` ships as `GitPulse.app` with `gitpulse-mcp`, `gitpulse-hook`, `gitpulse-ptyd`, `gitpulsed` | Say "beta.1 still uses the pre-rename names" |
| 9-step tour; Help or Settings "Privacy & Permissions" | On `main` the walkthrough has 9 steps (6 in beta.1), replayed from Help → Guided Walkthrough… or Settings → Appearance → Guided walkthrough; Privacy & Permissions (Help → Privacy & Permissions… or Settings → Privacy & Permissions) exists on `main` | Say "9 steps on `main`, 6 in beta.1"; scope Privacy & Permissions to `main` |
| Blast radius reports "unattributed lines" | It flags unattributed calls (`walk_incomplete`); per-line reporting is not at `HEAD` | Say "unattributed calls" |
| Windows "supported"; "Windows and Linux release CI builds exist" | beta.1 published macOS assets only (dmg, app.tar.gz, SHA256SUMS). CI is configured for Windows and Linux, but nothing for them is published or tested | "beta.1 is macOS only; CI is configured for Windows and Linux, but nothing for them is published or tested" |
| BYOK runners, the secrets vault and Jira/Trello as shipped | Re-checked 2026-12-25 on `main`, none of it in beta.1: SSH-host runners are in the app (**Fleet → SSH Runners & Cloud VMs**), and so is one-way issue import from Linear and Jira. The AWS option needs a `gitpulse-cloud` helper that is not in this repository. Trello has an adapter no screen uses, and there is no vault. Remote execution: beta.1 has none; on `main` Manvi (Claude Code conversations and, once turned on in Settings, Codex and custom ACP agents) can run on your SSH hosts | On `main`: agents on your own SSH hosts, and one-way Linear and Jira issue import. AWS runners, the secrets vault and Trello are planned, not shipped. |
| Wiki "no Waylode server"; "an opt-in relay exists" | beta.1 has no server, and `main` has none either: `wayloded --relay` always exits with an error in this build (`src-tauri/src/remote/mod.rs`, re-checked 2026-12-25) | Say that |
| "11 macOS wallpapers"; `cloud_vms` | 11 built-in wallpapers; `cloud_vms` has no code anywhere | Drop `cloud_vms` |
| "10 worktrees cost 1.8 MB"; "Run 8 agents"; "Six builds" | One manual measurement of one cloned `target`; no source for 8 or 6 | Scoped the 1.8 MB figure; dropped the counts |
| Conductor Cloud "shut down `2026-11-20`" | Conductor's v0.94.2 changelog (`2026-11-13`) says it isn't shutting down; the farewell page is gone | Removed from every doc; the migration guide no longer rests on a shutdown |
| Claude Code: A2A ✅ "Agent Teams mailbox (Claude-only)" | Also cross-session messaging between your own Claude Code sessions, including other machines and cloud | ✅ "Claude Code sessions only" |
| Agents filing follow-up tasks was "not found" | The Vibe Kanban MCP server has issue tools; Beads is an agent-first issue tracker | Claim 3 above: verification-gated `done`, built in |
| Merge train "not found in the 18 products" | GitHub, Graphite and Mergify run hosted merge queues for PRs | Claim 4 above: local, pre-push batch landing of agent worktrees |
| "Whale Song" read as the A2A protocol | A2A is an open Linux Foundation protocol for agent-to-agent delegation | Add once: "Whale Song is a local peer bus between agents on your machine. It does not implement the A2A protocol." |
| **Third pass (2026-11-28)** "Antigravity has no `PreToolUse` (by design)" | Antigravity supports a `PreToolUse` hook that can deny a call. Waylode's Antigravity plugin registers none on purpose: Antigravity IDE 2.32.1 denied every tool call a hook did not explicitly allow, and answering "allow" would override the user's own approvals (`src-tauri/src/workbench/agy_plugin.rs:28-33`) | "Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes)" |
| "Try live in browser", "live browser demo", "no install" | `waylode.vbcr.dev/waylode-app/index.html` serves the landing page byte-for-byte (same md5 as the root). No demo exists | Drop every demo link and line until a demo is deployed |
| "Try before installing" with the headless MCP | The MCP binary ships only inside the app (beta.1 assets are a dmg and an app.tar.gz). Its Git-backed read tools work in any MCP client for approved, trusted-folder or inert repositories (beta.1: only repositories trusted in the desktop app) | "Install first; read tools then work in any MCP client for trusted repositories" |
| `gitpulse-hook` "only does anything in Claude Code" | In Antigravity it delivers peer messages, session briefs and notifications (no `PreToolUse`); it is also the build-lease wrapper | Say that |
| Worktrees: "each agent gets its own worktree"; "Dock → Claude / Codex spawns worktrees" | Opt-in: a task attempt when you choose one or the checkout is busy, the dock's "Isolated Worktree Agent Split…", or Claude Code's own worktrees through the `WorktreeCreate` hook. A plain dock launch runs in the current checkout | Say that |
| "Land finished lanes from Work → Overview" | Work Overview has no merge action. Merge is in the sidebar worktree list and on a reviewed attempt in Work → Tasks | Name those |
| "5 views, 11 sections" | 5 views on `main` (4 in beta.1, no Manvi); 11 sections at HEAD | Add the availability |
| "Health → Host relief" | No such section. The panel is headed "Memory protection" inside Health → Host load | "Health → Host load → Memory protection" |
| Shared-checkout claim guard as a general radar layer | It is the Claude Code collision hook only; on `main`, not beta.1; claims from the last 5 minutes ask by default, `enforce` denies even in `bypassPermissions` | Claim 2 wording |
| Edit hook "only informs when DevMap shows different symbols" | It also only informs when the index is stale | Add "or the index is stale" |
| Review gate "blocks merging" | Opt-in, off by default, per repository (beta.1 and `main`) | Say "opt-in, off by default" |
| CAS pre-op undo snapshots "before agent git writes" | Only Claude Code's gated git commands (macOS only, best effort: logged as unsnapshotted if the deadline is missed), and a few of Waylode's own operations: force-moving a branch, creating an orphan branch, resolving conflicts in bulk, restacking and restoring a checkpoint. Reset, merge, cherry-pick, revert and branch delete take none | Whale Wake row |
| Graft; Manvi "JSON audit export"; "solo AI spend limits" | No Graft or audit-export code anywhere. The nearest real thing is an Anthropic spend cap (`manvi budget`) | Drop Graft and "JSON audit export"; say "an Anthropic spend cap (`manvi budget`)" |
| "Agents query tasks and load" over MCP | No host-load MCP tool or resource at HEAD; load is shown in the app only | Drop "and load" |
| Sparse-cone limits (3 hops, 256 files) as part of the radar | They bound sparse worktree creation, not the radar | Moved to claim 2's last bullet |
| "It is not an editor" | The file viewer has basic edit and save | "It is not a full code editor" |
| "Merge conflicts over every pair of worktrees" | Each pair of worktrees on different commits, up to 64; needs git 2.38+ | Whale Song card |
| `waylode_kickoff_agent` "starts the agent" or "only hands off" | Posts a handoff thread, registers claims and moves the card (skipped when there is no board); with `spawn` it also starts the lane in a Waylode terminal | Whale Song row |
| Missing: Claude Code `WorktreeCreate`/`WorktreeRemove` hooks; load-gate hook | Beta.1 and `main`. Worktree hooks are Claude Code only (CoW caches, `.worktreeinclude`, seeded DevMap store); two-way GitHub issue sync has an engine but no UI caller, so do not claim it; the load-gate hook refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode) | One line each in the feature copy |
| Competitor: Cursor "no task board, no A2A"; "parent→subagent only" | Cursor Projects (3.26.13+) has a coordinator that starts agents, a shared task list and board, and coordinator-to-coordinator messaging | ◐ A2A and board, Cursor only |
| Competitor: Warp A2A "◐ (subagents)" | Durable parent/child messaging; since 2026.11.19 third-party agents can wait for messages from other agents | ✅ parent/child messaging incl. third-party agents |
| Competitor: Zed "no commit graph found" | Zed 1.28.1 (2026-11-11) ships a Git Graph | Drop the absence claim |
| Competitor: Codex A2A "?" | Codex CLI agent mailbox (0.171.0, 2026-11-20) | ◐ CLI agent mailbox |
| Competitor: Claude Code and Codex "routines that run with the laptop shut" | True of Claude Code cloud routines; Codex has cloud tasks and local automations that need the machine awake | Say that |
| Competitor: Amp "cloud-centric", "sleep/wake" | Amp has a local CLI plus a cloud Orb per thread, and agent-to-agent messaging among Amp threads; no sleep/wake or multi-repo search found in its manual | Say that |
| Competitor: T3 Code A2A "outside agents over MCP" | Also `delegate_task` subagents (can run on another provider) and Labs workflows | ◐ cross-provider `delegate_task`; Labs workflows |
| Competitor: Tower "seven PR hosts" | Tower 18.5 (2026-11-25) added Gitea, Gitea Server, Forgejo and Codeberg: eight | "eight (Tower 18.5)" |
| Competitor: Conductor strengths | Routines (v0.85.0), iOS remote control of the Mac (v0.92.0), auto-resume at usage limits (v0.99.0) | Add to Conductor's row |
| Competitor: CodeGraph impact is "opt-in" | The default `codegraph_explore` tool already includes a blast-radius summary | Say that |
| Competitor: Augment "GA changelog" link | 404; the 2026-02-06 GA date still holds | Link the Augment blog post instead |
| Competitor: VS Code "✅ multi-root" | The Agents window does not support multi-root sessions yet | "multi-root (not in the Agents window)" |

**Applied on 2026-11-28** in the `main` checkout's working copy, not committed: `README.md`, `wiki/Home.md`,
`docs/WHY_WAYLODE.md`, `docs/launch/LAUNCH_PLAN.md`, and `docs/launch/SHOW_HN_AND_ESSAY.md`, which also gained FAQ
entries 8–9 on Agent Mail and code-graph MCP servers. `MIGRATING_FROM_CONDUCTOR.md` had no "not found" claims.
The list below is kept so the a2a-enhance branch's copies can be brought in line when they merge.

**Where these sentences lived.** Line numbers are from the `main` checkout's working copy on
2026-11-28. The `train/2026-11-28-primary` worktree has a different copy of `README.md`, `docs/WHY_WAYLODE.md` and
`docs/FEATURES.md`, and the a2a-enhance session holds claims on `README.md`, `WHY_WAYLODE.md`, `FEATURES.md` and
`LAUNCH_PLAN.md`. So search for the phrase rather than trusting the line numbers:
- `README.md`, lines 45–49
- `docs/WHY_WAYLODE.md`, lines 38 and 52–56, line 109, and the Claude Code column
- `docs/launch/LAUNCH_PLAN.md`, lines 77 and 134
- `wiki/Home.md`, lines 27–31
- `docs/launch/SHOW_HN_AND_ESSAY.md` and `docs/launch/MIGRATING_FROM_CONDUCTOR.md`, wherever they repeat "not found" or "Claude-only"

Replace "the 18 products we checked" with "the products listed in the Whale field guide (checked 2026-11-28)".

---

## 4. Copy kit

**Tagline options**
- *Waylode — call it Whale. One workspace for the agents you run.*
- *Your detected agents, in one Whale Pod.*
- *Whale Sonic sees the code. Whale Song lets agents talk. Whale Pod shows who is where.*

**Short pitch**
> Waylode (also called "Whale") is a free, local-first workspace for running many coding agents at once. It maps
> the code, flags likely collisions between agents, keeps your laptop responsive and lands the work.

**Long pitch**
> Waylode, also called Whale, is the open-source command centre for parallel coding agents. Its code graph
> (*Whale Sonic*) shows any agent that asks the blast radius of an edit across the worktrees Waylode creates for agents. Its peer bus
> (*Whale Song*) lets Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs message each other, and it can warn before their edits meet.
> Then it lands several branches in one atomic update (Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main`), while the load governor keeps the laptop responsive.

**Feature cards (website)**

| Card | Headline | Body | Proof |
|---|---|---|---|
| *Whale Sonic* · DevMap | Know what breaks before you edit | One code graph shared by the worktrees Waylode creates for agents, with each worktree's changes layered on top. Blast radius, affected tests, regression suspects. | `devmap_impact`, `waylode_codeintel_suspects` |
| *Whale Song* · A2A Peer Bus | Agents that talk, across vendors | Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs message each other and claim files. Claude Code and Antigravity sessions Waylode launched get messages delivered live; managed runs get them through Manvi; on `main`, Codex and Cursor sessions get them at hook boundaries (`peer-inbox`). Agents can ask the radar whether their edits meet another agent's in the same file or in the call graph. In Claude Code, a hook asks before an edit to a file another worktree has changed (the edit hook covers Claude Code only; A2A covers Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs). | `waylode_agent_*`, `waylode_worktree_radar` |
| *Whale Pod* · Fleet & Agents | See the agents you didn't start | Live Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil, Manvi and Cursor sessions, including ones you didn't start (not Grok), nested by parent, beside a grid of every repository. | `waylode_sessions`, `⌘⇧A`, `⌘⇧F` |
| *Whale Tide* · Load Governor | Parallel builds, no beachball | By default Waylode refuses to start another agent (it does not queue it) on memory pressure, swap, compressor or low disk; you can admit it anyway. It queues heavy cargo/go builds for a slot. On `main` (not beta.1), pressure relief also lowers the priority of agent trees and pauses the heaviest build subtree of a session Waylode launched. | **Admit anyway** in Health; Health → Host load → Memory protection |
| *Whale Migration* · Land Queue | Land several branches in one update | Several agent branches are trial-merged together in Git's object store and landed in one atomic update, all before you push. Worktrees panel, CLI and `waylode_worktree_merge_batch` MCP tool on `main`. | `waylode-worktree land-batch`, `waylode_worktree_merge_batch` |
| *Whale Baleen* · Manvi guards | Filter what Claude Code runs | In Claude Code, every shell command gets one of eight verdicts (Antigravity, Codex, Grok and Cursor run without it; Waylode's Antigravity plugin registers no `PreToolUse` hook, though Antigravity supports one). Repository trust is granted only from the desktop, and the commits and pushes Waylode makes are checked for secrets. A per-repository review gate can hold an agent attempt's commits until a person records a review. | `refs/gitpulse/ops/` undo snapshots |
| *Whale Bubble Net* · Task board | Agents add to your board | Agents file follow-up tasks you can launch from a card. "Done" waits for verification on the current commit. | `waylode_add_task`, `waylode_complete_task` |

**Narration line (video)**
> "Waylode — also called Whale — gives your agents three senses: Whale Sonic to see the code, Whale Song to talk to each
> other, and Whale Pod so you can see the agents it detects in one place."

**Honesty lines to keep next to any claim**
- Tested on macOS only. beta.1 is macOS only; CI is configured for Windows and Linux, but nothing for them is published or tested.
- There is no live browser demo and no separate MCP download (the MCP binary ships inside the app).
- "Not found" means not found in the pages we read on the date given, not "no other product has it".
- Waylode is not a full code editor (its file viewer has basic edit and save). In this release it has no cloud agents, no remote execution and no phone app; Conductor has cloud and an iOS app (Conductor Cloud, iOS remote control, routines and auto-resume). On `main`, Manvi can run Claude Code conversations and, once turned on in Settings, Codex and custom ACP agents on your SSH hosts.
- Beta `v0.2.0-beta.1` still uses the pre-rename names (`GitPulse.app`, `gitpulse-mcp`, `gitpulse_*` tools); Waylode names arrive in 0.2.0.
- Cross-vendor messaging and an MCP server are not Waylode firsts (Conductor v0.95.0 and v0.82.0).

---

## 5. Research record (2026-11-28)

Legend: ✅ stated by an official source · ◐ partial · ❌ the source says no · **?** not found in the pages read
(a **?** is not a "no").

### Code index and code graph

| Product | Index kind | Blast radius | Affected tests | Shared across worktrees | Exposed to other vendors' agents |
|---|---|---|---|---|---|
| Windsurf / Devin Desktop (Codemaps) | ◐ embeddings index; Codemaps are agent-written flow maps | ? | ? | ? | ? |
| Augment Context Engine | ◐ semantic search | ? | ? | ? (remote indexes default branches) | ✅ MCP, GA 2026-02-06 |
| Cursor | ◐ Instant Grep + older embedding index | ❌ not described | ? | ? | ? |
| Sourcegraph MCP / Amp | ✅ SCIP | ◐ single-hop `find_references` | ? | ? | ✅ MCP (Amp: local CLI plus a cloud Orb per thread; no multi-repo search found in its manual) |
| Claude Code | ◐ LSP via plugins | ◐ references, call hierarchy | ? | ? | n/a |
| JetBrains MCP / Junie / Air | ✅ IDE PSI index | ◐ `analyze_calls` | ◐ run configurations | ? | ✅ MCP |
| Kiro | ✅ Tree-sitter + optional LSP | ❌ no call hierarchy | ? | ? | ? |
| GitHub Copilot (VS Code) | ✅ semantic index + Usages | ◐ `#usages` (refs and implementations only) | ? (no affected tests found) | ? | ? |
| Serena | ✅ LSP | ◐ referencing symbols | ❌ | ? | ✅ MCP |
| Greptile | ✅ graph | ✅ review-time impact | ◐ | ? | ◐ review-focused MCP |
| codebase-memory-mcp | ✅ Tree-sitter graph + own type resolution | ✅ `detect_changes` | ◐ `scope: "tests"` (experimental, C/C++ harnesses) | ◐ worktrees indexed as separate projects | ✅ MCP |
| CodeGraph (colbymchenry) | ✅ Tree-sitter, SQLite | ✅ `codegraph_impact` (opt-in MCP tool); the default `codegraph_explore` tool already includes a blast-radius summary | ◐ `codegraph affected` (CLI, import-based) | ❌ warns when a worktree borrows the main checkout's index | ✅ MCP |
| Zed, Google Antigravity | ? | ? | ? | ? | ? |

### Multi-agent coordination

| Product | Agent ↔ agent messages | Claims / collision warning | Sees sessions it did not launch | Board; agents add tasks | Merge queue | Load-aware |
|---|---|---|---|---|---|---|
| MCP Agent Mail | ✅ cross-vendor (Claude Code, Codex, Gemini, Copilot CLI) | ◐ advisory glob leases + commit hook (paths only) | ◐ registered agents | ◐ pairs with Beads | ? | ? |
| Claude Code | ✅ Claude Code sessions only | ❌ task-claim lock only; docs warn same-file edits overwrite | ◐ Agent View lists its background sessions; `/list-agents` lists its live sessions (not bare mode) | ◐ task list, no board | ? | ◐ stops idle sessions under low memory |
| Cursor Projects (3.26.13+) | ◐ coordinators message each other (Cursor only) | ? | ? | ◐ Projects board and shared task list; the coordinator starts agents | ? | ? |
| Google Antigravity | ✅ Google agents only | ❌ none described | ? | ◐ `/tasks` is shell work | ? | ? |
| Warp (Oz) | ✅ parent/child messaging, including third-party agents (2026.11.19) | ? | ◐ CLI agents run in its terminal | ? | ? | ? |
| OpenAI Codex | ◐ CLI agent mailbox (0.171.0, 2026-11-20); subagents report to parent | ❌ docs warn of conflicts | ? | ? | ? | ◐ thread cap (`agents.max_concurrent_threads_per_session`) |
| GitHub Copilot Agent HQ | ? | ◐ one-click conflict resolution | ◐ across GitHub surfaces | ◐ assign to several vendors | ? | ? |
| Windsurf 2.0 | ? | ? | ? | ◐ Agent Command Center (human-facing) | ? | ? |
| Vibe Kanban | ? | ? | ? | ✅ board; MCP server with issue tools (these need a self-hosted Vibe Kanban cloud); community-maintained since 2026-04-10 | ? | ? |
| Beads | ? | ? | ? | ◐ agent-first issue tracker, no board found | ? | ? |
| GitHub merge queue, Graphite, Mergify | n/a | n/a | n/a | n/a | ✅ hosted, for PRs after push (Graphite and Mergify stack-aware) | n/a |
| Superset / Paradev | ◐ via CLI/MCP | ❌ docs: changes can still conflict | ? | ◐ Linear intake | ? | ? |
| Sculptor | ? | ◐ flags merge conflicts (method not stated) | ? | ? | ? | ? |
| GitKraken Desktop | ? | ◐ branch/worktree name checks only | ✅ outside sessions, 6 vendors (Nov 2026) | ◐ Launchpad | ? | ? |
| T3 Code | ◐ outside agents message threads over MCP; cross-provider `delegate_task` subagents; Labs workflows (agent steps, schedules, issue/PR triggers) | ? | ? | ◐ thread sidebar | ? | ◐ agents deprioritised on Linux, no admission |
| Conductor | ✅ cross-vendor: Claude Code, Codex, Cursor or OpenCode agents start and message other agents' chats (v0.95.0, 2026-11-16) | ? | ? | ◐ status-grouped sidebar (Backlog to Done); agents set workspace status (v0.95.0) | ? | ◐ resource-usage inspector; v0.96.0 changelog shows memory-pressure gating of subagents and new chats; routines (v0.85.0), iOS remote control (v0.92.0) and auto-resume at usage limits (v0.99.0). Documented admission control with a human override was not found |
| Emdash, Nimbalyst, Claude Squad, container-use, Factory, Devin, Kilo Code | ? or isolation only | ? | ◐ Emdash: installed CLIs only | ◐ intake from trackers | ? | ? |

### Product updates added in the 2026-11-28 re-audit

Re-audited 2026-11-28 (third pass) against `03c546fdc` and `v0.2.0-beta.1`: the competitor rows above and below were checked against vendor sources current on that date. Not re-checked in the third pass: Cursor's Electron, Git GUI, persistent PTY and load cells; Serena, Greptile's MCP, JetBrains Air and Junie; Terragon, Crystal and Nimbalyst; telemetry cells; GitHub's and Mergify's merge queues. Re-audited 2026-11-28. These come from the re-audit's reading of the
changelogs and docs named in each row, not reopened by hand in this pass.

| Product | Update | Date / version | Source |
|---|---|---|---|
| Conductor | Cross-vendor agent chats: Claude Code, Codex, Cursor or OpenCode agents start and message other agents' chats | v0.95.0, 2026-11-16 | [changelog](https://www.conductor.build/changelog) |
| Conductor | "Conductor MCP" server | v0.82.0, 2026-08-20 | same |
| Conductor | Conductor Cloud (v0.78.0); v0.94.2 says it isn't shutting down | 2026-11-13 | same |
| Conductor | iOS app (v0.90.0); runtime is Electron since v0.95.0 (Tauri before); multi-repo experimental (v0.101.0); resource-usage inspector and a memory-pressure check implied for new chats (v0.96.0); status-grouped sidebar, agents set workspace status (v0.95.0) | see rows | same |
| OpenAI Codex app | Linux preview (2026-08-11); multi-folder projects (2026-07-30); thread cap `agents.max_concurrent_threads_per_session`; `codex mcp-server` removed (2026-09-05); agent-to-agent messaging seen only in changelog PRs | as listed | [Codex changelog](https://learn.chatgpt.com/docs/changelog) |
| Claude Code | Git GUI is partial: the Desktop app has a diff view with line comments and PR + CI status. Agent View lists its background sessions; `/list-agents` lists its live sessions (not bare mode) | 2026-11 | [Desktop docs](https://code.claude.com/docs/en/desktop) |
| VS Code | Code graph is partial: `#usages` gives references and implementations, no affected tests. Codex in the Agents window needs the experimental Agent Host; the extension-based Codex runs in the Chat view | 2026-11 | [workspace context](https://code.visualstudio.com/docs/copilot/reference/workspace-context) |
| T3 Code | An Electron app (no longer "early"); Actions: PRs and CI checks (◐); PTY: persistent scrollback and a background service (◐); agents deprioritised on Linux, no admission | 2026-11 | project docs and source |
| Warp | Code Review panel (no commit graph found); CLI agents run in its terminal (◐ unlaunched detection); durable parent/child messaging, third-party agents can wait for messages from other agents (2026.11.19) | 2026-11 | [Warp docs](https://docs.warp.dev/agent-platform/cloud-agents/orchestration/multi-agent-runs/) |
| Zed | Ships a Git Graph (so "no commit graph found" is withdrawn) | 1.28.1, 2026-11-11 | [Zed 1.28.1](https://zed.dev/releases/stable/1.28.1) |
| Cursor | Projects (3.26.13+): a coordinator that starts agents, a shared task list and board, and coordinator-to-coordinator messaging | 2026-11 | [Cursor Projects](https://cursor.com/docs/agent/projects) |
| OpenAI Codex | CLI agent mailbox | 0.171.0, 2026-11-20 (0.172.0, 2026-11-24) | [Codex changelog](https://learn.chatgpt.com/docs/changelog) |
| Amp | Agents can start and message other Amp agents and move files between them; local CLI plus a cloud Orb per thread | 2026-11 | [Amp manual](https://ampcode.com/manual) |
| Conductor | Routines (scheduled or GitHub Action trigger, v0.85.0), iOS remote control of the Mac (v0.92.0), auto-resume at Claude Code or Codex usage limits (v0.99.0); the same-file warning is in its docs, not the changelog | 2026-11 | [parallel agents](https://www.conductor.build/docs/concepts/parallel-agents) |
| VS Code | The Agents window does not support multi-root sessions yet | 2026-11 | [Agents window](https://code.visualstudio.com/docs/agents/run/agents-window) |
| GitKraken | MCP server with 22 tools; collision check is branch/worktree names only | 2026-11 | [MCP tools reference](https://help.gitkraken.com/mcp/MCP-tools-reference/) |
| OpenCode | 200+ providers, LSP, permissions in `opencode.jsonc` | 2026-11 | project docs |
| Antigravity (Google) | `invoke_subagent` (Boost, Swarm, Teamwork), messaging among its own agents, subagent worktrees | 2026-11 | [subagents](https://antigravity.google/docs/subagents) |
| Windsurf | "Windsurf 2.0 / Devin Desktop" | 2026-11 | [Devin Desktop docs](https://docs.devin.ai/desktop/codemaps) |
| Cursor | No MCP server mode found; cloud environments span up to 300 repos | 2026-11 | [Cursor docs](https://cursor.com/docs/configuration/worktrees) |
| GitButler, Paradev, Tower | GitButler: agents drive it via the `but` CLI. Paradev: an Electron orchestrator for parallel CLI agents in worktrees. Tower: runtime `?` unless sourced; names eight hosting services | 2026-11 | project sites |

**Electron evidence.** Claude.app, Cursor.app and ChatGPT.app (which hosts Codex) bundle Electron, checked in the app
bundles on the author's Mac. T3 Code, VS Code, Conductor (v0.95.0) and GitKraken are from source and changelogs.

**Not covered:** primary docs for Jules and Roo; Antigravity's and Zed's code-index docs; the Cursor 3.x changelog
entries (read from search summaries only). Terragon shut down on 2026-02-09, and Crystal was deprecated in favour of
Nimbalyst in February 2026.

**A2A, the protocol.** A2A is an open Linux Foundation protocol (Apache-2.0, spec v1.0) for agents to hand work to
each other. Its site says MCP connects an agent to tools, and A2A connects agents to other agents. Waylode's
"A2A Peer Bus" is a local feature with that purpose. It is not an implementation of the protocol.

### Sources

- **Code index:**
  - [Devin Desktop Codemaps](https://docs.devin.ai/desktop/codemaps), [Windsurf local indexing](https://docs.windsurf.com/context-awareness/local-indexing)
  - [Augment Context Engine MCP](https://docs.augmentcode.com/context-services/mcp/overview) ([GA announcement](https://www.augmentcode.com/blog/context-engine-mcp-now-live))
  - [Cursor indexing](https://cursor.com/docs/context/codebase-indexing), [Cursor worktrees](https://cursor.com/docs/configuration/worktrees)
  - [Sourcegraph MCP](https://sourcegraph.com/mcp)
  - [Claude Code tools](https://code.claude.com/docs/en/tools-reference), [Claude Code code intelligence](https://code.claude.com/docs/en/plugins/code-intelligence)
  - [JetBrains MCP server](https://www.jetbrains.com/help/idea/mcp-server.html), [Kiro code intelligence](https://kiro.dev/docs/tools/code-intelligence/), [VS Code workspace context](https://code.visualstudio.com/docs/copilot/reference/workspace-context)
  - [Serena](https://github.com/oraios/serena), [Greptile graph](https://www.greptile.com/docs/how-greptile-works/graph-based-codebase-context), [codebase-memory-mcp](https://github.com/DeusData/codebase-memory-mcp), [CodeGraph](https://github.com/colbymchenry/codegraph)
- **Coordination:**
  - [MCP Agent Mail (Rust)](https://github.com/Dicklesworthstone/mcp_agent_mail_rust)
  - Claude Code: [cross-session messaging](https://code.claude.com/docs/en/cross-session-messaging), [agent view](https://code.claude.com/docs/en/agent-view), [agent teams](https://code.claude.com/docs/en/agent-teams), [hooks](https://code.claude.com/docs/en/hooks)
  - [Antigravity subagents](https://antigravity.google/docs/subagents), [Warp multi-agent runs](https://docs.warp.dev/agent-platform/cloud-agents/orchestration/multi-agent-runs/), [Codex subagents](https://learn.chatgpt.com/docs/agent-configuration/subagents), [GitHub Agent HQ](https://github.blog/news-insights/company-news/welcome-home-agents/)
  - [Vibe Kanban](https://github.com/BloopAI/vibe-kanban) ([MCP server](https://vibekanban.com/docs/integrations/vibe-kanban-mcp-server), [shutdown notice](https://vibekanban.com/blog/shutdown)), [Beads](https://github.com/gastownhall/beads), [Graphite merge queue](https://graphite.com/docs/graphite-merge-queue), [Mergify stacks and queue](https://mergify.com/blog/stacked-prs-without-a-new-git-workflow), [Superset](https://github.com/superset-sh/superset), [Emdash](https://github.com/generalaction/emdash), [Nimbalyst](https://github.com/Nimbalyst/nimbalyst), [Sculptor](https://imbue.com/sculptor/), [Claude Squad](https://github.com/smtg-ai/claude-squad), [container-use](https://github.com/dagger/container-use)
  - [A2A protocol](https://a2a-protocol.org/latest/)
- **Name screening:** web searches on 2026-11-28 for "Whale Echo", "Whale Tide", "Whale Wake", "Whale Sonic" and "Baleen".

Verified first-hand on 2026-11-28 (page opened, quoted):
- Agent Mail's vendor list, glob reservations and commit hook
- Claude Code cross-session messaging (v2.1.224+, Claude Code sessions only)
- Claude Code agent view's low-memory supervisor
- codebase-memory-mcp's `detect_changes`, test scope and worktree handling
- CodeGraph's impact and affected tests
- Vibe Kanban's sunsetting and the bloop shutdown notice (2026-04-10)
- Second audit: Conductor's v0.94.2 "isn't shutting down" entry, T3 Code's multi-repo projects doc, GitKraken's outside-session rows (6 vendors), and CodeGraph's borrowed-index warning (`src/sync/worktree.ts`)

Second-audit corrections taken from an auditor's reading, not reopened by hand: Agent Mail's licence rider, codebase-memory-mcp's experimental C/C++ test selection, CodeGraph's opt-in MCP impact tool, Claude Code's LSP call hierarchy, Tower's PR hosts (eight since Tower 18.5, 2026-11-25; the pre-18.5 four-host baseline was not re-checked), and the VS Code harness page.

Sourced in the re-audit: the Electron runtime cells (see "Electron evidence" above). Conductor now has an MCP server (v0.82.0), so its "no MCP server mode found" cell is withdrawn. Still unsourced: the "no MCP server mode found" cells for VS Code and Cursor beyond the pages read.

From search results only, not opened:
- the Vibe Kanban MCP server's tool scope
- the Graphite and Mergify merge queues
- Beads (its page summary was empty; its role as an agent-first tracker comes from its tagline and the Agent Mail docs)

The other cells come from research agents' reading of the linked pages.
