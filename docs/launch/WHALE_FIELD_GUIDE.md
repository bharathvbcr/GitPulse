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
| *Whale Song* | **A2A Peer Bus** for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs, plus structured asks, the collision radar and file claims, merge prediction (`waylode_merge_conflicts`, `git merge-tree` over each pair of worktrees on different commits, up to 64; needs git 2.38+), the kickoff handoff (`waylode_kickoff_agent`: it posts a handoff thread, registers claims and moves the card, skipped when there is no board; with its `spawn` argument it also starts the lane in a Waylode terminal, macOS only; without `spawn` it starts no agent) and `waylode_landed` (whether and how a commit reached base) | Whales talk to each other across distance. | "Agents from different vendors talk to each other instead of overwriting each other." |
| *Whale Pod* | **Fleet & Agents tree**, with live detection of Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil, Manvi and Cursor sessions Waylode did not launch (not Grok), plus crash/reboot recovery: an app-wide notice lists the sessions a crash cut off and "Reopen all" relaunches the Claude Code and Antigravity ones with resume, parents first (on `main`, not in beta.1) | A pod is the group that travels together. | "The agents we can detect, every worktree, every repository, in one view." |

### Proposed additions (owner to approve or veto)

| Nickname | Canonical feature | Why the whale fits | One-line pitch |
|---|---|---|---|
| *Whale Tide* | **Host-Load Governor**: launch admission (refused, not queued, on memory pressure, swap, compressor or low disk), build slot leases, idle-session parking (Claude Code and Antigravity sessions Waylode launched), and **pressure relief** (on `main`, not in beta.1; default on): on sustained memory pressure it lowers the priority of agent process trees, then slows and finally pauses (`SIGSTOP`) the heaviest build subtree of a Waylode-launched session in a trusted repo, resuming it when memory recovers | The tide decides how much water comes in. | "Work comes in at the rate your laptop can take." |
| *Whale Migration* | **Land Queue merge train**: AIMD batching (engine and `waylode-worktree land-batch` CLI on `main`; batch UI and MCP tool coming in 0.2.0), `git replay` stack restacking (on `main`), ODB conflict proposals (the CLI lists and sweeps them; no shipped path creates one yet) | Whales migrate in groups and arrive together. | "Finished branches travel together and land in one atomic update; the combined result is not re-tested." |
| *Whale Baleen* | **Manvi guards** (command gate and Signal Guard: Claude Code only), person-granted repository trust, the `dc-redact` secret gate on commits and pushes Waylode makes, undo snapshots, and the **review gate** (opt-in, off by default, per repository: when on, an agent attempt's commits cannot be merged or cherry-picked until a person records a review; in beta.1 and `main`) | Baleen filters what the whale takes in. Water passes, the harmful parts stay out. | "In Claude Code, commands are filtered before they run." |
| *Whale Bubble Net* | **Task board**: agents file follow-up tasks; `done` waits for passed verification; each task run is an attempt in its own worktree (review it, merge the verified commit, or discard it); `waylode_import_tasks` loads Markdown briefs and `waylode_merge_tasks` folds duplicates | Humpbacks hunt together by blowing a ring of bubbles that herds the catch into one place. | "People and agents herd the work onto one board, and nothing is done until it is verified." |
| *Whale Wake* (optional) | **Ledger, provenance and turn checkpoints** (opt-in only by hand-editing `turn_checkpoints.enabled` in `tools.json`, no setting in the app; macOS only; Claude Code at turn start and end, Antigravity at turn end only). Capture and the MCP tool are in beta.1; the in-app list and diff are on `main`; **there is no restore button**, and undo is via `refs/gitpulse/ops/` snapshots (macOS only, best effort: taken before Claude Code's gated git commands and Waylode's own UI git operations, logged as unsnapshotted if the deadline is missed) | A wake is the trail a whale leaves behind. | "The trail every agent leaves: what changed and why, with undo through snapshots." |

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
   - **How it works:** AIMD-sized batches are trial-merged through `git merge-tree --stdin` in an object quarantine ([land_queue.rs:1466](../../src-tauri/src/engine/land_queue.rs)). Nothing in the batch path verifies each branch, and **the combined batch is not re-tested** (the scratch step passes a no-op verifier and is off by default). The engine, the desktop command `cmd_worktree_merge_batch` and the `waylode-worktree land-batch` CLI are on `main`, not in beta.1; there is no batch UI button and no MCP tool at `HEAD` (both coming in 0.2.0). The same area covers `git replay` stack restacking (on `main`, from the Work view's stack viewer) and ODB conflict proposals ([land_proposals.rs:1419](../../src-tauri/src/engine/land_proposals.rs)); the CLI lists and sweeps `refs/gitpulse/proposals/`, but no shipped path creates a proposal yet.
   - **Closest found:**
     - Hosted merge queues already batch PRs **and test the combined batch** on the server after push: GitHub's merge queue, Graphite's stack-aware queue, and Mergify. Waylode does not re-test the batch, so it complements them rather than replacing them.
     - Copilot Agent HQ offers one-click conflict resolution.
     - None of the agent workspaces checked lands agent worktrees locally.
   - **Say (once the batch UI and MCP tool ship in 0.2.0; today it is the CLI):** "Land several agent branches on your machine in one atomic update, trial-merged together, before you push. The combined result is not re-tested."
5. **Admission control before launch, not cleanup after** (*Whale Tide*).
   - **How it works:** by default Waylode refuses (does not queue) an agent launch on memory pressure, swap, compressor or low disk, says why, and offers a human-only **Admit anyway** (it lasts two minutes, after a system dialog). Heavy builds queue for slots (the lease wrapper is on `PATH` in sessions Waylode launched and in Claude Code sessions with Waylode's hook; Unix). A Claude Code load-gate hook also refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode) (beta.1 and `main`). On `main` (not beta.1), pressure relief also lowers the priority of running agent trees and pauses the heaviest build subtree of a Waylode-launched session when pressure keeps rising.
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
| Land queue "verified in a CoW scratch checkout" | The scratch step passes a no-op verifier and is off by default (`land_queue.rs` ~664 and ~891 at `HEAD`); there is no batch UI or MCP tool at `HEAD` | Claim 4 above: no per-branch verification, batch not re-tested, CLI on `main`, UI and MCP tool coming in 0.2.0 |
| "Verified batch" / "each branch verified before submit" | Nothing in the batch path verifies each branch, and the combined batch is not re-tested | "Lands several branches in one atomic update (CLI on `main`; batch UI and MCP tool coming in 0.2.0); the combined result is not re-tested" |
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
| Turn checkpoints "restore" | Opt-in only by hand-editing `turn_checkpoints.enabled` in `tools.json`; macOS only; Claude Code at turn start and end, Antigravity at turn end only. Capture and the MCP tool are in beta.1; the in-app list and diff are on `main` (added after the tag); no restore button | Whale Wake row |
| Connect wires up every agent | **Settings → Agents → Connect your agent** covers Claude Code and Codex. Antigravity gets the plugin synced automatically (when session alerts' configure-agents option is on; Unix). Cursor is not registered | Say that |
| StackedStore "new on `main`" / "every worktree" | Shipped in `v0.2.0-beta.1`; covers the worktrees Waylode creates for agents (MCP default is a copy) | Claim 1 wording |
| 77 or 87 MCP tools; "330+" native commands | 86 tools on `main` (74 `waylode_*` + 12 `devmap_*`); beta.1 ships 66 as `gitpulse_*`; 4 prompts, 12 resources (10 facets, a manifest and a health document); 410 native commands at `HEAD`. 77 and 87 are working-tree only | Use 86 on `main` (66 in beta.1) and 410 |
| Beta installs as `Waylode.app` with `waylode-mcp` | `v0.2.0-beta.1` ships as `GitPulse.app` with `gitpulse-mcp`, `gitpulse-hook`, `gitpulse-ptyd`, `gitpulsed` | Say "beta.1 still uses the pre-rename names" |
| 9-step tour; Help or Settings "Privacy & Permissions" | On `main` the walkthrough has 9 steps (6 in beta.1), replayed from Help → Guided Walkthrough… or Settings → Appearance → Guided walkthrough; Privacy & Permissions (Help → Privacy & Permissions… or Settings → Privacy & Permissions) exists on `main` | Say "9 steps on `main`, 6 in beta.1"; scope Privacy & Permissions to `main` |
| Blast radius reports "unattributed lines" | It flags unattributed calls (`walk_incomplete`); per-line reporting is not at `HEAD` | Say "unattributed calls" |
| Windows "supported"; "Windows and Linux release CI builds exist" | beta.1 published macOS assets only (dmg, app.tar.gz, SHA256SUMS). CI is configured for Windows and Linux, but nothing for them is published or tested | "beta.1 is macOS only; CI is configured for Windows and Linux, but nothing for them is published or tested" |
| BYOK runners, the secrets vault and Jira/Trello as shipped | None of them exists at HEAD (no Jira, Trello, vault or runner code). Remote execution: beta.1 has none; on `main` Mavi (Claude Code conversations) can run on your SSH hosts | BYOK runners, the secrets vault and Jira/Trello are planned, not shipped. |
| Wiki "no Waylode server"; "an opt-in relay exists" | beta.1 has no server. On `main` (not beta.1) an off-by-default, CLI-only (`wayloded --relay`) remote-approval relay exists for paid tiers | Say that |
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
| "5 views, 11 sections" | 5 views on `main` (4 in beta.1, no Mavi); 11 sections at HEAD | Add the availability |
| "Health → Host relief" | No such section. The panel is headed "Memory protection" inside Health → Host load | "Health → Host load → Memory protection" |
| Shared-checkout claim guard as a general radar layer | It is the Claude Code collision hook only; on `main`, not beta.1; claims from the last 5 minutes ask by default, `enforce` denies even in `bypassPermissions` | Claim 2 wording |
| Edit hook "only informs when DevMap shows different symbols" | It also only informs when the index is stale | Add "or the index is stale" |
| Review gate "blocks merging" | Opt-in, off by default, per repository (beta.1 and `main`) | Say "opt-in, off by default" |
| CAS pre-op undo snapshots "before agent git writes" | Only Claude Code's gated git commands (and Waylode's own UI git operations), macOS only, best effort: logged as unsnapshotted if the deadline is missed | Whale Wake row |
| Graft; Manvi "JSON audit export"; "solo AI spend limits" | No Graft or audit-export code anywhere. The nearest real thing is an Anthropic spend cap (`manvi budget`) | Drop Graft and "JSON audit export"; say "an Anthropic spend cap (`manvi budget`)" |
| "Agents query tasks and load" over MCP | No host-load MCP tool or resource at HEAD; load is shown in the app only | Drop "and load" |
| Sparse-cone limits (3 hops, 256 files) as part of the radar | They bound sparse worktree creation, not the radar | Moved to claim 2's last bullet |
| "It is not an editor" | The file viewer has basic edit and save | "It is not a full code editor" |
| "Merge conflicts over every pair of worktrees" | Each pair of worktrees on different commits, up to 64; needs git 2.38+ | Whale Song card |
| `waylode_kickoff_agent` "starts the agent" or "only hands off" | Posts a handoff thread, registers claims and moves the card (skipped when there is no board); with `spawn` it also starts the lane in a Waylode terminal (macOS only) | Whale Song row |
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
> Then it lands several branches in one atomic update (CLI on `main`; batch UI and MCP tool coming in 0.2.0; the combined result is not re-tested), while the load governor keeps the laptop responsive.

**Feature cards (website)**

| Card | Headline | Body | Proof |
|---|---|---|---|
| *Whale Sonic* · DevMap | Know what breaks before you edit | One code graph shared by the worktrees Waylode creates for agents, with each worktree's changes layered on top. Blast radius, affected tests, regression suspects. | `devmap_impact`, `waylode_codeintel_suspects` |
| *Whale Song* · A2A Peer Bus | Agents that talk, across vendors | Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs message each other and claim files. Claude Code and Antigravity sessions Waylode launched get messages delivered live; managed runs get them through Manvi; on `main`, Codex and Cursor sessions get them at hook boundaries (`peer-inbox`). Agents can ask the radar whether their edits meet another agent's in the same file or in the call graph. In Claude Code, a hook asks before an edit to a file another worktree has changed (the edit hook covers Claude Code only; A2A covers Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs). | `waylode_agent_*`, `waylode_worktree_radar` |
| *Whale Pod* · Fleet & Agents | See the agents you didn't start | Live Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil, Manvi and Cursor sessions, including ones you didn't start (not Grok), nested by parent, beside a grid of every repository. | `waylode_sessions`, `⌘⇧A`, `⌘⇧F` |
| *Whale Tide* · Load Governor | Parallel builds, no beachball | By default Waylode refuses to start another agent (it does not queue it) on memory pressure, swap, compressor or low disk; you can admit it anyway. It queues heavy cargo/go builds for a slot. On `main` (not beta.1), pressure relief also lowers the priority of agent trees and pauses the heaviest build subtree of a session Waylode launched. | **Admit anyway** in Health; Health → Host load → Memory protection |
| *Whale Migration* · Land Queue | Land several branches in one update | Several agent branches are trial-merged together in Git's object store and landed in one atomic update, all before you push. CLI on `main`; batch UI and MCP tool coming in 0.2.0. The combined result is not re-tested. | `waylode-worktree land-batch` |
| *Whale Baleen* · Manvi guards | Filter what Claude Code runs | In Claude Code, every shell command gets one of eight verdicts (Antigravity, Codex, Grok and Cursor run without it; Waylode's Antigravity plugin registers no `PreToolUse` hook, though Antigravity supports one). Repository trust is granted only from the desktop, and the commits and pushes Waylode makes are checked for secrets. A per-repository review gate can hold an agent attempt's commits until a person records a review. | `refs/gitpulse/ops/` undo snapshots |
| *Whale Bubble Net* · Task board | Agents add to your board | Agents file follow-up tasks you can launch from a card. "Done" waits for verification on the current commit. | `waylode_add_task`, `waylode_complete_task` |

**Narration line (video)**
> "Waylode — also called Whale — gives your agents three senses: Whale Sonic to see the code, Whale Song to talk to each
> other, and Whale Pod so you can see the agents it detects in one place."

**Honesty lines to keep next to any claim**
- Tested on macOS only. beta.1 is macOS only; CI is configured for Windows and Linux, but nothing for them is published or tested.
- There is no live browser demo and no separate MCP download (the MCP binary ships inside the app).
- "Not found" means not found in the pages we read on the date given, not "no other product has it".
- Waylode is not a full code editor (its file viewer has basic edit and save). In this release it has no cloud agents, no remote execution and no phone app; Conductor has cloud and an iOS app (Conductor Cloud, iOS remote control, routines and auto-resume). On `main`, Mavi can run Claude Code conversations on your SSH hosts.
- Beta `v0.2.0-beta.1` still uses the pre-rename names (`GitPulse.app`, `gitpulse-mcp`, `gitpulse_*` tools); Waylode names arrive in 0.2.0.
- Cross-vendor messaging and an MCP server are not Waylode firsts (Conductor v0.95.0 and v0.82.0).

---

## 5. Canonical parity matrix and research record

<!-- parity-matrix:field-guide-summary:start -->
### Git clients parity (17 dimensions, verified `2026-12-15`)

_Generated from [`docs/perf-data/parity-matrix.json`](../perf-data/parity-matrix.json) · verified `2026-12-15` against Waylode `583b6408a`. Legend: ✅ verified yes · ◐ partial · ❌ verified no · **?** unverified (never rendered as ✅ or ❌) · n/a._

| Dimension | **Waylode** (`583b6408a`) | [Tower](https://www.git-tower.com/features/all-features) | [Fork](https://git-fork.com/) | [Sublime Merge](https://www.sublimemerge.com/) | [GitKraken Desktop](https://help.gitkraken.com/gitkraken-desktop/) | [GitHub Desktop](https://docs.github.com/en/desktop) | [lazygit](https://github.com/jesseduffield/lazygit) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **Staging** | ✅ File staging, commit composer, and secret gate (`dc-redact`) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Working copy staging and commit view ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Local changes staging and commit panel ([2026-12-15](https://git-fork.com/)) | ✅ Files view staging and commit workflow ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Commit panel file staging and unstaging ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ✅ Changes list file selection and commit ([2026-12-15](https://docs.github.com/en/desktop)) | ✅ Interactive TUI file staging and commit ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Hunk and line editing** | ✅ Hunk and line staging plus split/unified diff ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Chunk and single-line staging and discard ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Hunk and line-by-line staging and discard ([2026-12-15](https://git-fork.com/)) | ✅ Hunk and line staging/discard in native diff view ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Hunk and line staging/discard in diff view ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ✅ Include/exclude individual lines and hunks in commits ([2026-12-15](https://docs.github.com/en/desktop)) | ✅ Line-by-line and hunk staging/discard in patch mode ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Interactive rebase** | ✅ Interactive rebase plus `git replay` branch stack restacking ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Drag-and-drop interactive rebase, squash, fixup, and edit ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Visual interactive rebase sheet (squash, fixup, reorder, drop) ([2026-12-15](https://git-fork.com/)) | ✅ Built-in interactive rebase editor ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Interactive rebase UI on commit graph ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ◐ Squash, amend, and reorder commits; not full interactive rebase ([2026-12-15](https://docs.github.com/en/desktop)) | ✅ Full interactive rebase in commits panel (squash, fixup, drop, reorder) ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Stash** | ✅ Stash create, inspect, apply, pop, and drop ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Stash creation, inspection, and selective apply ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Stash manager with diff preview and partial stash ([2026-12-15](https://git-fork.com/)) | ✅ Stash list, diff inspection, apply, and pop ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Stash creation, pop, apply, and graph visibility ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ◐ Branch-switch stash and restore; no multi-stash manager UI ([2026-12-15](https://docs.github.com/en/desktop)) | ✅ Dedicated stash panel with apply, pop, drop, and patch view ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Submodules and LFS** | ◐ Submodule management plus LFS storage audit; no dedicated LFS track UI ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Dedicated Submodules and Git LFS management ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Submodule management and Git LFS support ([2026-12-15](https://git-fork.com/)) | ✅ Submodule navigation and Git LFS support ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Submodule panel and Git LFS integration ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ◐ Git LFS support; limited submodule management ([2026-12-15](https://docs.github.com/en/desktop)) | ◐ Submodule panel supported; LFS workflow relies on git hooks/CLI ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Blame** | ✅ Blame toggle with code-age timeline and regression suspects ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Built-in file blame view with commit navigation ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Blame view with revision history ([2026-12-15](https://git-fork.com/)) | ✅ Built-in blame view with age heatmap ([2026-12-15](https://www.sublimemerge.com/)) | ✅ File blame and history inspection ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ? Built-in blame view not verified in official GitHub Desktop docs | ? Dedicated blame view not verified in official lazygit README |
| **History and search** | ✅ Lane-solved commit graph, commit search, `dcgrep` repo search, and `:`/`::` symbol palette ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Commit history graph and multi-criteria search ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Commit graph and fast history search ([2026-12-15](https://git-fork.com/)) | ✅ Commit graph and structured query search (`file:`, `author:`, `contents:`) ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Commit graph with filter and search ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ◐ Linear branch history list and commit filter; no multi-branch graph ([2026-12-15](https://docs.github.com/en/desktop)) | ✅ Branch graph, commit log, and interactive filter/search ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Undo** | ✅ Reflog HEAD moves with undo plus best-effort CAS pre-op snapshots (`refs/gitpulse/ops/`, macOS) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Undo (`⌘Z`) for Git actions and reflog recovery ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Reflog viewer and reset/undo actions ([2026-12-15](https://git-fork.com/)) | ✅ Reflog and undo/redo support ([2026-12-15](https://www.sublimemerge.com/)) | ✅ One-click Undo/Redo toolbar for Git operations ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ◐ Undo most recent commit; no full reflog browser ([2026-12-15](https://docs.github.com/en/desktop)) | ✅ Reflog-backed undo (`z`) and redo (`Ctrl+z`) ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Commit signing** | ◐ Honors repo Git signing config and verifies selected commit signatures; no in-app key wizard ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/src-tauri/src/engine/commit_signature.rs)) | ✅ GPG and SSH commit signing and signature verification ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ GPG commit signing support ([2026-12-15](https://git-fork.com/)) | ✅ GPG/SSH commit signing and signature verification badges ([2026-12-15](https://www.sublimemerge.com/)) | ✅ GPG commit signing configuration in preferences ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ◐ Respects Git `commit.gpgsign` config; no built-in key setup UI ([2026-12-15](https://docs.github.com/en/desktop)) | ◐ Honors Git GPG/SSH signing configuration ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Keyboard coverage** | ✅ 8-mode command palette (`⌘K`) and custom keybinding recorder (`main`) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ Quick Actions command palette and keyboard shortcuts ([2026-12-15](https://www.git-tower.com/features/all-features)) | ✅ Command palette and keyboard-driven navigation ([2026-12-15](https://git-fork.com/)) | ✅ Command palette and customizable JSON keybindings ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Fuzzy Finder command palette and keyboard shortcuts ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/)) | ◐ Standard shortcuts; no customizable keymap documented ([2026-12-15](https://docs.github.com/en/desktop)) | ✅ 100% keyboard-first TUI with customizable keybindings ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Accessibility** | ◐ Reduced-motion support, keyboard focus management, and ARIA landmarks; full screen-reader audit pending ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/CUSTOMIZATION.md)) | ? Accessibility conformance not verified in official Tower docs | ? Accessibility conformance not verified in official Fork docs | ? Accessibility conformance not verified in official Sublime Merge docs | ? Accessibility conformance not verified in official GitKraken docs | ✅ Documented keyboard and screen-reader accessibility support ([2026-12-15](https://docs.github.com/en/desktop)) | ? Screen-reader accessibility not verified in official lazygit docs |
| **Startup and memory footprint** | ? No cross-product startup or memory benchmark committed in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` |
| **Large-repo graph speed** | ◐ Synthetic 100k-row lane solve ~41 ms / assembly ~58 ms; no head-to-head client comparison measured · `docs/PERFORMANCE.md#L1376-L1399` ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/PERFORMANCE.md)) | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` |
| **Parallel worktree agents** | ✅ Multi-vendor parallel worktree agents with APFS CoW caches and `StackedStore` DevMap ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ◐ Human-driven Git worktree UI; no parallel agent runner documented ([2026-12-15](https://www.git-tower.com/features/worktrees)) | ◐ Git worktree management for humans; no agent orchestration ([2026-12-15](https://git-fork.com/)) | ◐ Git worktree support for humans; no agent orchestration ([2026-12-15](https://www.sublimemerge.com/)) | ✅ Agents view with 1 worktree per agent session across 6 vendors ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/agents/)) | ❌ No built-in parallel agent worktree runner documented ([2026-12-15](https://docs.github.com/en/desktop)) | ◐ Git worktrees panel for humans; no built-in agent runner ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Collision detection and A2A coordination** | ◐ Cross-vendor peer bus, unlaunched session detection, and 3-layer CSR/ODB radar (on demand; automatic edit hook in Claude Code only) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)) | ❌ No agent messaging or collision radar ([2026-12-15](https://www.git-tower.com/features/all-features)) | ❌ Pure Git client; no A2A coordination ([2026-12-15](https://git-fork.com/)) | ❌ Pure Git client; no A2A coordination ([2026-12-15](https://www.sublimemerge.com/)) | ◐ Detects outside sessions (6 vendors) and checks branch/worktree names only; no A2A bus ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/agents/)) | ❌ Pure Git client; no A2A coordination ([2026-12-15](https://docs.github.com/en/desktop)) | ❌ Pure Git TUI; no A2A coordination ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Code-graph impact and affected tests** | ✅ Stacked DevMap AST graph (`StackedStore`), blast radius, affected tests, regression suspects, and 86-tool MCP server ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ❌ No code-graph impact analysis or MCP server (`gittower` CLI only) ([2026-12-15](https://www.git-tower.com/help/guides/integration/cli-tool/mac)) | ❌ No AST code graph or MCP server ([2026-12-15](https://git-fork.com/)) | ❌ No AST code graph or MCP server ([2026-12-15](https://www.sublimemerge.com/)) | ◐ Exposes 22-tool MCP server; no AST blast radius or affected-test graph documented ([2026-12-15](https://help.gitkraken.com/mcp/MCP-tools-reference/)) | ❌ No AST code graph or MCP server ([2026-12-15](https://docs.github.com/en/desktop)) | ❌ No AST code graph or MCP server ([2026-12-15](https://github.com/jesseduffield/lazygit)) |
| **Policy guards, load scheduling, and task board** | ◐ Host-load admission + build slots + pressure relief, verification-gated 5-col Kanban, and Manvi 8-status command gate (Claude Code hook only) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)) | ❌ No agent command gate, host-load scheduler, or agent task board ([2026-12-15](https://www.git-tower.com/features/all-features)) | ❌ Pure Git client; no agent policy, load, or task gates ([2026-12-15](https://git-fork.com/)) | ❌ Pure Git client; no agent policy, load, or task gates ([2026-12-15](https://www.sublimemerge.com/)) | ◐ Allow/Deny approvals and Launchpad board; no host-load admission scheduler ([2026-12-15](https://help.gitkraken.com/gitkraken-desktop/agents/)) | ❌ Pure Git client; no agent policy, load, or task gates ([2026-12-15](https://docs.github.com/en/desktop)) | ❌ Pure Git TUI; no agent policy, load, or task gates ([2026-12-15](https://github.com/jesseduffield/lazygit)) |

**Sources (official documentation and repositories):**

- **Waylode:** [github.com/bharathvbcr/GitPulse](https://github.com/bharathvbcr/GitPulse) · [github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md) · [github.com/bharathvbcr/GitPulse/blob/main/src-tauri/src/engine/commit_signature.rs](https://github.com/bharathvbcr/GitPulse/blob/main/src-tauri/src/engine/commit_signature.rs) · [github.com/bharathvbcr/GitPulse/blob/main/docs/CUSTOMIZATION.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/CUSTOMIZATION.md) · [github.com/bharathvbcr/GitPulse/blob/main/docs/PERFORMANCE.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/PERFORMANCE.md) · [github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)
- **Tower:** [www.git-tower.com/features/all-features](https://www.git-tower.com/features/all-features) · [www.git-tower.com/features/worktrees](https://www.git-tower.com/features/worktrees) · [www.git-tower.com/help/guides/integration/cli-tool/mac](https://www.git-tower.com/help/guides/integration/cli-tool/mac)
- **Fork:** [git-fork.com](https://git-fork.com/)
- **Sublime Merge:** [www.sublimemerge.com](https://www.sublimemerge.com/)
- **GitKraken Desktop:** [help.gitkraken.com/gitkraken-desktop](https://help.gitkraken.com/gitkraken-desktop/) · [help.gitkraken.com/gitkraken-desktop/agents](https://help.gitkraken.com/gitkraken-desktop/agents/) · [help.gitkraken.com/mcp/MCP-tools-reference](https://help.gitkraken.com/mcp/MCP-tools-reference/)
- **GitHub Desktop:** [docs.github.com/en/desktop](https://docs.github.com/en/desktop)
- **lazygit:** [github.com/jesseduffield/lazygit](https://github.com/jesseduffield/lazygit)

### Agent workbenches parity (17 dimensions, verified `2026-12-15`)

_Generated from [`docs/perf-data/parity-matrix.json`](../perf-data/parity-matrix.json) · verified `2026-12-15` against Waylode `583b6408a`. Legend: ✅ verified yes · ◐ partial · ❌ verified no · **?** unverified (never rendered as ✅ or ❌) · n/a._

| Dimension | **Waylode** (`583b6408a`) | [Claude Code](https://code.claude.com/docs/en/overview) | [Codex app](https://developers.openai.com/codex) | [Cursor](https://cursor.com/docs/agent) | [T3 Code](https://github.com/pingdotgg/t3code) | [Conductor](https://www.conductor.build/changelog) | [Vibe Kanban](https://github.com/BloopAI/vibe-kanban) | [Orca](https://github.com/stablyai/orca) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **Staging** | ✅ File staging, commit composer, and secret gate (`dc-redact`) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ◐ Desktop diff view and git CLI via agent; no dedicated staging index GUI ([2026-12-15](https://code.claude.com/docs/en/desktop)) | ◐ Diff and PR review workflow; no full staging index GUI documented ([2026-12-15](https://openai.com/index/introducing-the-codex-app)) | ✅ Built-in VS Code Source Control staging view ([2026-12-15](https://cursor.com/docs/agent)) | ◐ Diff, commit, and PR actions in source-control panel ([2026-12-15](https://github.com/pingdotgg/t3code)) | ◐ Workspace diff and PR flow; no full staging index GUI documented ([2026-12-15](https://www.conductor.build/changelog)) | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Hunk and line editing** | ✅ Hunk and line staging plus split/unified diff ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ? Desktop diff view supports line comments; hunk staging not verified | ? Not verified in official Codex docs | ✅ VS Code stage/revert selected ranges and hunks ([2026-12-15](https://cursor.com/docs/agent)) | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Interactive rebase** | ✅ Interactive rebase plus `git replay` branch stack restacking ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ? CLI git rebase only; no GUI interactive rebase verified | ? Not verified in official Codex docs | ? Not verified in built-in Cursor docs without extensions | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Stash** | ✅ Stash create, inspect, apply, pop, and drop ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ? Not verified in official Claude Code docs | ? Not verified in official Codex docs | ✅ VS Code Source Control stash commands ([2026-12-15](https://cursor.com/docs/agent)) | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Submodules and LFS** | ◐ Submodule management plus LFS storage audit; no dedicated LFS track UI ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ? Not verified in official Claude Code docs | ? Not verified in official Codex docs | ? Not verified in official Cursor docs | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Blame** | ✅ Blame toggle with code-age timeline and regression suspects ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ? Not verified in official Claude Code docs | ? Not verified in official Codex docs | ? Not verified without third-party extensions | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **History and search** | ✅ Lane-solved commit graph, commit search, `dcgrep` repo search, and `:`/`::` symbol palette ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ? No commit graph UI verified in official Claude Code docs | ? No commit graph UI verified in official Codex docs | ◐ Editor workspace search; built-in commit graph not verified ([2026-12-15](https://cursor.com/docs/context/codebase-indexing)) | ? No commit graph UI verified in official T3 Code docs | ? No commit graph UI verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Undo** | ✅ Reflog HEAD moves with undo plus best-effort CAS pre-op snapshots (`refs/gitpulse/ops/`, macOS) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ? Git reflog undo UI not verified in official Claude Code docs | ? Not verified in official Codex docs | ? Git reflog undo UI not verified in official Cursor docs | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Commit signing** | ◐ Honors repo Git signing config and verifies selected commit signatures; no in-app key wizard ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/src-tauri/src/engine/commit_signature.rs)) | ? Not verified in official Claude Code docs | ? Not verified in official Codex docs | ? Not verified in official Cursor docs | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Keyboard coverage** | ✅ 8-mode command palette (`⌘K`) and custom keybinding recorder (`main`) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ◐ CLI slash commands and keybindings; Desktop shortcuts limited ([2026-12-15](https://code.claude.com/docs/en/overview)) | ? Keybinding customization not verified in official Codex docs | ✅ Full VS Code command palette and keybindings ([2026-12-15](https://cursor.com/docs/agent)) | ? Keybinding coverage not verified in official T3 Code docs | ? Keybinding coverage not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Accessibility** | ◐ Reduced-motion support, keyboard focus management, and ARIA landmarks; full screen-reader audit pending ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/CUSTOMIZATION.md)) | ? Accessibility conformance not verified in official Claude Code docs | ? Accessibility conformance not verified in official Codex docs | ◐ Inherits VS Code accessibility primitives; agent UI audit not verified ([2026-12-15](https://cursor.com/docs/agent)) | ? Not verified in official T3 Code docs | ? Not verified in official Conductor docs | ? Not verified in official Vibe Kanban docs | ? Not verified in official Orca repository docs |
| **Startup and memory footprint** | ? No cross-product startup or memory benchmark committed in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` |
| **Large-repo graph speed** | ◐ Synthetic 100k-row lane solve ~41 ms / assembly ~58 ms; no head-to-head client comparison measured · `docs/PERFORMANCE.md#L1376-L1399` ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/PERFORMANCE.md)) | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` | ? Not measured in `docs/PERFORMANCE.md` |
| **Parallel worktree agents** | ✅ Multi-vendor parallel worktree agents with APFS CoW caches and `StackedStore` DevMap ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ✅ `--worktree` isolated parallel sessions (Claude only) ([2026-12-15](https://code.claude.com/docs/en/worktrees)) | ✅ Parallel Codex worktree threads across multi-folder projects (OpenAI only) ([2026-12-15](https://openai.com/index/introducing-the-codex-app)) | ✅ Parallel agent worktrees (single-root) and Cloud VMs ([2026-12-15](https://cursor.com/docs/configuration/worktrees)) | ✅ Per-thread worktrees with multi-repo projects and multi-provider adapters ([2026-12-15](https://github.com/pingdotgg/t3code)) | ✅ Parallel worktree workspaces across Claude, Codex, Cursor, and OpenCode ([2026-12-15](https://www.conductor.build/docs/concepts/parallel-agents)) | ✅ Parallel coding agent workspaces driven from Kanban tasks ([2026-12-15](https://github.com/BloopAI/vibe-kanban)) | ✅ Worktree-based parallel coding agent desktop workspace ([2026-12-15](https://github.com/stablyai/orca)) |
| **Collision detection and A2A coordination** | ◐ Cross-vendor peer bus, unlaunched session detection, and 3-layer CSR/ODB radar (on demand; automatic edit hook in Claude Code only) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)) | ◐ Agent Teams and cross-session messaging (Claude only); docs warn same-file edits overwrite ([2026-12-15](https://code.claude.com/docs/en/agent-teams)) | ◐ CLI agent mailbox (0.171.0); no call-graph collision warning ([2026-12-15](https://learn.chatgpt.com/docs/changelog)) | ◐ Projects coordinators message each other (Cursor only, 3.26.13+); no call-graph collision radar ([2026-12-15](https://cursor.com/docs/agent/projects)) | ◐ Cross-provider `delegate_task` subagents and MCP thread messaging; no call-graph collision radar verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ◐ Cross-vendor agent chats (v0.95.0); docs warn agents in one workspace can edit the same files ([2026-12-15](https://www.conductor.build/docs/concepts/parallel-agents)) | ? Cross-agent collision warning and A2A messaging not verified in official docs | ? Cross-agent collision warning and A2A messaging not verified in official Orca docs |
| **Code-graph impact and affected tests** | ✅ Stacked DevMap AST graph (`StackedStore`), blast radius, affected tests, regression suspects, and 86-tool MCP server ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md)) | ◐ LSP references and call hierarchy via plugins plus `claude mcp serve`; no shared worktree impact/affected-tests graph ([2026-12-15](https://code.claude.com/docs/en/plugins/code-intelligence)) | ❌ No AST blast-radius graph; MCP client only (`codex mcp-server` removed) ([2026-12-15](https://learn.chatgpt.com/docs/changelog)) | ◐ Instant Grep and embedding index; blast radius and affected-test graph not described ([2026-12-15](https://cursor.com/docs/context/codebase-indexing)) | ◐ Exposes `/mcp` endpoint; no AST blast-radius or affected-tests graph documented ([2026-12-15](https://github.com/pingdotgg/t3code)) | ◐ Conductor MCP server (v0.82.0); no AST blast-radius or affected-tests graph documented ([2026-12-15](https://www.conductor.build/changelog)) | ◐ MCP server for task/workspace orchestration; no AST code-graph impact documented ([2026-12-15](https://vibekanban.com/docs/integrations/vibe-kanban-mcp-server)) | ? Not verified in official Orca repository docs |
| **Policy guards, load scheduling, and task board** | ◐ Host-load admission + build slots + pressure relief, verification-gated 5-col Kanban, and Manvi 8-status command gate (Claude Code hook only) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)) | ◐ Hooks + permissions and low-memory idle supervisor; no verification-gated Kanban board ([2026-12-15](https://code.claude.com/docs/en/hooks)) | ◐ OS sandbox + approvals, thread cap (`agents.max_concurrent_threads_per_session`), and Triage inbox ([2026-12-15](https://learn.chatgpt.com/docs/agent-configuration/subagents)) | ◐ Allowlists/hooks and Projects board (3.26.13+); no host-load admission control verified ([2026-12-15](https://cursor.com/docs/agent/projects)) | ◐ Approval prompts, Linux deprioritization, and Thread Sidebar inbox; no admission control or verification-gated Kanban ([2026-12-15](https://github.com/pingdotgg/t3code)) | ◐ Human approvals, status-grouped sidebar, and memory-pressure check (v0.96.0); no documented human-override admission or verification-gated `done` ([2026-12-15](https://www.conductor.build/changelog)) | ◐ Kanban board with MCP issue tools (cloud-backed); no host-load scheduler or verification-gated `done` verified ([2026-12-15](https://vibekanban.com/docs/integrations/vibe-kanban-mcp-server)) | ? Not verified in official Orca repository docs |

**Sources (official documentation and repositories):**

- **Waylode:** [github.com/bharathvbcr/GitPulse](https://github.com/bharathvbcr/GitPulse) · [github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/FEATURES.md) · [github.com/bharathvbcr/GitPulse/blob/main/src-tauri/src/engine/commit_signature.rs](https://github.com/bharathvbcr/GitPulse/blob/main/src-tauri/src/engine/commit_signature.rs) · [github.com/bharathvbcr/GitPulse/blob/main/docs/CUSTOMIZATION.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/CUSTOMIZATION.md) · [github.com/bharathvbcr/GitPulse/blob/main/docs/PERFORMANCE.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/PERFORMANCE.md) · [github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/WHY_WAYLODE.md)
- **Claude Code:** [code.claude.com/docs/en/overview](https://code.claude.com/docs/en/overview) · [code.claude.com/docs/en/desktop](https://code.claude.com/docs/en/desktop) · [code.claude.com/docs/en/worktrees](https://code.claude.com/docs/en/worktrees) · [code.claude.com/docs/en/agent-teams](https://code.claude.com/docs/en/agent-teams) · [code.claude.com/docs/en/plugins/code-intelligence](https://code.claude.com/docs/en/plugins/code-intelligence) · [code.claude.com/docs/en/hooks](https://code.claude.com/docs/en/hooks)
- **Codex app:** [developers.openai.com/codex](https://developers.openai.com/codex) · [openai.com/index/introducing-the-codex-app](https://openai.com/index/introducing-the-codex-app) · [learn.chatgpt.com/docs/changelog](https://learn.chatgpt.com/docs/changelog) · [learn.chatgpt.com/docs/agent-configuration/subagents](https://learn.chatgpt.com/docs/agent-configuration/subagents)
- **Cursor:** [cursor.com/docs/agent](https://cursor.com/docs/agent) · [cursor.com/docs/context/codebase-indexing](https://cursor.com/docs/context/codebase-indexing) · [cursor.com/docs/configuration/worktrees](https://cursor.com/docs/configuration/worktrees) · [cursor.com/docs/agent/projects](https://cursor.com/docs/agent/projects)
- **T3 Code:** [github.com/pingdotgg/t3code](https://github.com/pingdotgg/t3code)
- **Conductor:** [www.conductor.build/changelog](https://www.conductor.build/changelog) · [www.conductor.build/docs/concepts/parallel-agents](https://www.conductor.build/docs/concepts/parallel-agents)
- **Vibe Kanban:** [github.com/BloopAI/vibe-kanban](https://github.com/BloopAI/vibe-kanban) · [vibekanban.com/docs/integrations/vibe-kanban-mcp-server](https://vibekanban.com/docs/integrations/vibe-kanban-mcp-server)
- **Orca:** [github.com/stablyai/orca](https://github.com/stablyai/orca)

### Manvi & Mavi chat parity: Waylode vs. T3 Code and Orca (14 dimensions, verified `2026-12-15`)

_Generated from [`docs/perf-data/parity-matrix.json`](../perf-data/parity-matrix.json) · verified `2026-12-15` against Waylode `583b6408a`. Legend: ✅ verified yes · ◐ partial · ❌ verified no · **?** unverified (never rendered as ✅ or ❌) · n/a._

| Dimension | **Waylode** (`583b6408a`) | [T3 Code](https://github.com/pingdotgg/t3code) | [Orca](https://github.com/stablyai/orca) |
| --- | --- | --- | --- |
| **Structured turn timeline** | ✅ Typed Mavi timeline collapses tool runs by verb with failure counts and file chips ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Typed turn timeline for coding-agent tool calls and messages ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Tool-run collapsing semantics not verified in official Orca docs |
| **Inline permission approvals** | ✅ In-place Allow/Deny cards with proposed diff/command, host-echoed input, and no single-key allow ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Inline approval prompts inside agent threads ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Inline approval behavior not verified in official Orca docs |
| **Structured AskUserQuestion cards** | ✅ `MaviQuestion.svelte` choice cards; declined/unanswered returns explicit `QUESTION_DECLINED` refusal ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Explicit refusal contract for declined `AskUserQuestion` not verified in T3 Code docs | ? Not verified in official Orca docs |
| **Live per-turn diffs and Other attribution** | ✅ Read-only worktree fingerprint per turn separates agent `structuredPatch` edits from 'Other' changes ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Diff panel for thread changes; separate 'Other' non-tool attribution not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Per-turn diff attribution not verified in official Orca docs |
| **Subagent stream and approval isolation** | ✅ Subagent prose stays with its Task row while its permission requests surface in the main flow ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Supports `delegate_task` subagents; main-flow approval surfacing not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Subagent stream/approval isolation not verified in official Orca docs |
| **Queued turns and persistent drafts** | ✅ Visible turn queue with rollback to composer draft on failure/exit and per-thread saved drafts ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Queue-to-draft recovery across quit not verified in official T3 Code docs | ? Not verified in official Orca docs |
| **Transcript-backed session resume** | ✅ Seeds earlier turns from local or SSH Claude Code JSONL transcripts (bounded 16 MiB / 4,000 lines) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Persistent threads and background service scrollback ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Transcript resume behavior not verified in official Orca docs |
| **Bidirectional chat to terminal handoff** | ✅ Continue in terminal / Bring back to Mavi / Continue in Mavi with one-process-per-conversation lock ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Per-thread handoff documented; one-process-per-conversation chat↔dock lock not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Chat-to-terminal handoff not verified in official Orca docs |
| **Spawned child terminal cards** | ✅ `MaviChildTabs.svelte` tracks `needs_input`/`done` child tabs and cleans up unprotected children on forget ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Spawned child terminal cards not verified in official T3 Code docs | ? Not verified in official Orca docs |
| **Remote SSH execution** | ◐ System `ssh` stdio transport with remote fingerprinting and transcript resume; stops on disconnect (no remote daemon yet) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ T3 Connect over LAN/Tailscale with web and mobile access ([2026-12-15](https://www.mintlify.com/pingdotgg/t3code/guides/desktop-app)) | ? Remote SSH execution not verified in official Orca docs |
| **Multi-provider chat backends** | ◐ Claude Code structured stream-json only today; Codex (`codex app-server`) listed in Not yet ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Broad multi-provider support via ACP and provider adapters ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Exact chat provider adapter matrix not verified in official Orca docs |
| **Worktree-scoped chat threads** | ✅ One live local Mavi thread per worktree with automatic sibling `mavi/<slug>` worktree creation ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Per-thread Git worktrees ([2026-12-15](https://github.com/pingdotgg/t3code)) | ✅ Git worktree isolation per workspace/agent session ([2026-12-15](https://github.com/stablyai/orca)) |
| **Policy command gate and stream redaction** | ✅ Manvi 8-status command gate, repo trust, host-echoed approvals, and `dc-redact` before ring/UI ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Approval prompts; write-time credential redaction and deterministic 8-status policy verdicts not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Policy guard and stream redaction not verified in official Orca docs |
| **Image attachments and turn file restore** | ❌ Explicitly listed under Not yet in `docs/MAVI.md` (no image attachments or turn-restore button) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Not verified in official T3 Code docs | ? Not verified in official Orca docs |

**Sources (official documentation and repositories):**

- **Waylode:** [github.com/bharathvbcr/GitPulse](https://github.com/bharathvbcr/GitPulse) · [github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)
- **T3 Code:** [github.com/pingdotgg/t3code](https://github.com/pingdotgg/t3code) · [www.mintlify.com/pingdotgg/t3code/guides/desktop-app](https://www.mintlify.com/pingdotgg/t3code/guides/desktop-app)
- **Orca:** [github.com/stablyai/orca](https://github.com/stablyai/orca)
<!-- parity-matrix:field-guide-summary:end -->

### Historical specialist research record (2026-11-28)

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
