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
| *Whale Song* | **A2A Peer Bus** for Claude Code, Antigravity, Codex and Manvi-managed runs, plus structured asks, the collision radar and file claims, merge prediction (`waylode_merge_conflicts`, `git merge-tree` over every pair of worktrees), the kickoff handoff (`waylode_kickoff_agent`) and `waylode_landed` (whether and how a commit reached base) | Whales talk to each other across distance. | "Agents from different vendors talk to each other instead of overwriting each other." |
| *Whale Pod* | **Fleet & Agents tree**, with live detection of Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil and Manvi sessions Waylode did not launch (not Grok or Cursor), plus crash/reboot recovery: an app-wide notice lists the sessions a crash cut off and "Reopen all" relaunches the Claude Code and Antigravity ones with resume, parents first (on `main`, not in beta.1) | A pod is the group that travels together. | "The agents we can detect, every worktree, every repository, in one view." |

### Proposed additions (owner to approve or veto)

| Nickname | Canonical feature | Why the whale fits | One-line pitch |
|---|---|---|---|
| *Whale Tide* | **Host-Load Governor**: launch admission (refused, not queued, on memory pressure, swap, compressor or low disk), build slot leases, idle-session parking (Claude Code and Antigravity sessions Waylode launched), and **pressure relief** (on `main`, not in beta.1; default on): on sustained memory pressure it lowers the priority of agent process trees, then slows and finally pauses (`SIGSTOP`) the heaviest build subtree of a Waylode-launched session in a trusted repo, resuming it when memory recovers | The tide decides how much water comes in. | "Work comes in at the rate your laptop can take." |
| *Whale Migration* | **Land Queue merge train**: AIMD batching (engine and `waylode-worktree land-batch` CLI on `main`; batch UI and MCP tool coming in 0.2.0), `git replay` stack restacking (on `main`), ODB conflict proposals (the CLI lists and sweeps them; no shipped path creates one yet) | Whales migrate in groups and arrive together. | "Finished branches travel together and land in one atomic update; the combined result is not re-tested." |
| *Whale Baleen* | **Manvi guards** (command gate and Signal Guard: Claude Code only), desktop-only repository trust, the `dc-redact` secret gate on commits and pushes Waylode makes, undo snapshots, and the **review gate** (when on for a repository, an agent attempt's commits cannot be merged or cherry-picked until a person records a review; in beta.1 and `main`) | Baleen filters what the whale takes in. Water passes, the harmful parts stay out. | "In Claude Code, commands are filtered before they run." |
| *Whale Bubble Net* | **Task board**: agents file follow-up tasks; `done` waits for passed verification; each task run is an attempt in its own worktree (review it, merge the verified commit, or discard it); `waylode_import_tasks` loads Markdown briefs and `waylode_merge_tasks` folds duplicates | Humpbacks hunt together by blowing a ring of bubbles that herds the catch into one place. | "People and agents herd the work onto one board, and nothing is done until it is verified." |
| *Whale Wake* (optional) | **Ledger, provenance and turn checkpoints** (opt-in, macOS only; Claude Code at turn start and end, Antigravity at turn end only). The app lists and diffs checkpoints; **there is no restore button at HEAD**, and undo is via `refs/gitpulse/ops/` snapshots | A wake is the trail a whale leaves behind. | "The trail every agent leaves: what changed and why, with undo through snapshots." |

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
   - **Scope:** this covers agent-launched worktrees and Claude Code's worktree-create hook. Worktrees made in the Worktrees panel or by `waylode_worktree_create` get their own full copy unless zero-copy is turned on.
   - **Closest found:** codebase-memory-mcp maps a worktree's uncommitted changes, but indexes linked worktrees as *separate projects* with no shared base. CodeGraph treats a worktree that resolves the main checkout's index as a hazard and warns about it. No vendor ADE documents index sharing across worktrees.
   - **Say:** "We found no other tool that layers each agent's uncommitted edits over one shared code index."
2. **Collision warnings that look past file names** (*Whale Song*). Layer 2 checks 1-hop callers and callees in the call graph; see the tests `radar_detects_cross_file_1hop_caller_callee_collision_over_zero_copy_csr` and `radar_is_strictly_read_only_and_detects_live_1hop_csr_without_writing_overlays` in `src-tauri/src/engine/agent_bus.rs`. Layer 3 runs a quarantined `git merge-tree`. Layer 1 is file and symbol claims.
   - **Closest found:**
     - MCP Agent Mail: advisory glob reservations and a pre-commit hook. It matches file paths only.
     - Claude Code Agent Teams: the docs say two teammates editing one file overwrite each other.
     - Sculptor: flags merge conflicts but does not say how.
   - **How agents use it:** they run the radar on demand (`waylode_worktree_radar`); it does not warn automatically. Layer 3 sees committed work only (ODB budget 15 s inside the 25 s radar; the sparse cone walk goes outbound only, at most 3 hops and 256 files). The `PreToolUse` hook (Claude Code only) does not call the radar. It asks before an edit to a file another worktree has uncommitted changes to, unless DevMap shows the edits touch different symbols (then it only informs). In a shared checkout another live session's claim asks by default; `enforce` denies and `off` is advisory.
   - **Say:** "The only collision check we found that looks at the call graph, not just the file name."
3. **Agent work is not `done` until it is verified, built in** (*Whale Bubble Net*).
   - **How it works:** an agent's `done` is held in Review until verification passes on the worktree's current `HEAD` ([intake.rs:1966](../../src-tauri/src/workbench/intake.rs)). `waylode_add_task` is duplicate-gated and revision-checked.
   - **Closest found:**
     - Agents filing tasks is **not** unique. The Vibe Kanban MCP server gives agents tools for issues and workspaces, and Beads is an issue tracker built for agents.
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
   - **How it works:** by default Waylode refuses (does not queue) an agent launch on memory pressure, swap, compressor or low disk, says why, and offers a human-only **Admit anyway**. Heavy builds queue for slots. On `main` (not beta.1), pressure relief also lowers the priority of running agent trees and pauses the heaviest build subtree of a Waylode-launched session when pressure keeps rising.
   - **Closest found:** Claude Code's supervisor stops *idle* sessions when memory stays low. That reacts after the fact. Codex caps threads (`agents.max_concurrent_threads_per_session`) and Jules uses plan caps. Conductor has a resource-usage inspector, and its v0.96.0 changelog implies a memory-pressure check on new chats; no documented admission with a human override was found.
   - **Say:** "Waylode decides whether your laptop can take another agent before it starts one."

### Claim 6: moved out of "claims that hold"

6. **Detecting agents it did not launch is shared, not unique** (*Whale Pod*). This moved out of "claims that hold" in the second audit and is kept here so the numbering stays stable.
   - **How it works:** Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil and Manvi sessions are found by process scan and registry. Grok and Cursor sessions are not detected.
   - **Also does it:** GitKraken Desktop's Agents view (help page dated November 2026) shows sessions started outside it, for Claude Code, Codex CLI, Copilot CLI, Cursor CLI, Gemini CLI and OpenCode. Claude Code lists its own sessions that bind an inbox socket (not bare-mode sessions). Warp runs CLI agents inside its own terminal (◐).
   - **Say (as a feature, not a first):** "Waylode sees the Claude Code, Codex, Antigravity, DevCouncil and Manvi sessions you started in a terminal, not just the ones it launched."

### Claims that hold, continued

7. **Regression suspects and confidence-tiered dead code** (*Whale Sonic*). These are a backward call walk plus line blame ([suspects.rs:193](../../src-tauri/src/codeintel/suspects.rs)), and dead symbols at 0.9 (act on it) versus 0.4 (unconfirmed). No "which recent change likely caused this failure" feature was found in any product checked.

### Claims to drop or narrow

| Old claim (2026-11-27 copy) | What we found | Replace with |
|---|---|---|
| A cross-vendor A2A bus was "not found in the 18 products" | **MCP Agent Mail** (MIT licence with a rider restricting OpenAI and Anthropic) offers a mailbox across Claude Code, Codex CLI, Gemini CLI and Copilot CLI | "Cross-vendor messaging **built into the workspace that also sees the sessions, worktrees and tasks**" — a feature, not a first |
| AST blast radius with affected tests was "not found" | **codebase-memory-mcp** (`detect_changes`; experimental C/C++ test selection) and **CodeGraph** (`codegraph_impact` as an opt-in MCP tool; `codegraph affected` on the CLI) cover parts of this locally | "No major ADE we checked documents blast radius plus affected tests for its agents (Cursor, Windsurf, Copilot, Claude Code, Kiro, JetBrains, Sourcegraph). Open-source MCP servers do. Waylode builds it into the workspace, over a stacked index." |
| A "3-layer cross-agent file collision warning" was "not found" | Agent Mail has file reservations plus a commit hook | Claim 2 above: the call-graph layer is what we did not find |
| Claude Code: load-aware scheduling ❌ | Its supervisor stops idle sessions when memory stays low | ◐ "reactive: stops idle sessions under low memory" |
| Claude Code: unlaunched detection ◐ "background sessions only" | It lists live local Claude Code sessions that bind an inbox socket, so not bare-mode sessions (v2.1.224+; v2.1.234+ on native Windows) | ◐ "its own sessions only (Claude Code)" |
| Waylode is unusual in detecting agents it did not launch | GitKraken Desktop shows outside-started sessions for six vendors | Claim 6 above: a feature, not a first |
| Land queue "verified in a CoW scratch checkout" | The scratch step passes a no-op verifier and is off by default (`land_queue.rs` ~664 and ~891 at `HEAD`); there is no batch UI or MCP tool at `HEAD` | Claim 4 above: no per-branch verification, batch not re-tested, CLI on `main`, UI and MCP tool coming in 0.2.0 |
| "Verified batch" / "each branch verified before submit" | Nothing in the batch path verifies each branch, and the combined batch is not re-tested | "Lands several branches in one atomic update (CLI on `main`; batch UI and MCP tool coming in 0.2.0); the combined result is not re-tested" |
| ODB conflict proposals "stored" for unclean merges | No shipped path creates one; the CLI only lists and sweeps `refs/gitpulse/proposals/` | Drop it, or "no shipped path creates one yet" |
| `PreToolUse` hook "enforces" the 3-layer radar | The hook does not call the radar; it asks on same-file uncommitted overlap unless DevMap shows different symbols, and another live session's claim asks by default (`enforce` denies, `off` is advisory) | Claim 2 above: radar on demand, hook asks |
| Governor "admits, queues or sheds" launches, "on memory pressure only" | Launches are refused (not queued) on memory pressure, swap, compressor or low disk, with a human-only **Admit anyway**; only cargo/go builds queue | Whale Tide card and claim 5 wording |
| Conductor: "single-vendor teams cannot talk across providers" / "cross-vendor messaging is a Waylode first" | Conductor v0.95.0 (2026-11-16): Claude Code, Codex, Cursor or OpenCode agents start and message other agents' chats; Conductor MCP (v0.82.0, 2026-08-20) | "Cross-vendor messaging **built into the workspace that also sees the sessions, worktrees and tasks**": a feature, not a first. Never "only Waylode" for cross-vendor A2A or for an MCP server |
| "Each agent gets a policy guard" / "every agent shell command is gated" | The `PreToolUse` command gate (Manvi's 8-status gate), the collision hook and Signal Guard are **Claude Code only**. Antigravity has no `PreToolUse` by design; the Codex plugin ships no hooks; Grok and Cursor get none. Git writes through Waylode's MCP tools are gated for any client, and Manvi-managed runs ask for approval in the app | Name Claude Code as the one vendor with the shell-command hooks; never name only Antigravity as unguarded |
| "Every vendor" / "every live session" detected | Detected: Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil, Manvi. Not Grok, not Cursor | List the five |
| A2A "delivered live" to every peer | Live delivery is for Claude Code and Antigravity sessions Waylode launched (the delivery hook leaves sessions it did not launch); managed runs get messages through Manvi; Codex polls `waylode_agent_inbox` / `waylode_agent_wait` (file-watch waits, FSEvents on macOS, up to 45 s) | Wording in the Whale Song card |
| "Send to agent" reaches any agent | A live Claude Code or Antigravity session, or a Manvi managed run | Name those |
| Secret gate "checks agent commits" | `dc-redact` checks the commits **and pushes** Waylode makes, not an agent's own raw `git commit` | Say that |
| Signal Guard "agents cannot kill Waylode" | It refuses Claude Code agents' `pkill`/`killall` pattern kills that would reach Waylode or an agent session | Say that |
| Turn checkpoints "restore" | Opt-in, macOS only; Claude Code at turn start and end, Antigravity at turn end only. Listing and diffing are in the app; no restore button at `HEAD` | Whale Wake row |
| Connect wires up every agent | **Settings → Agents → Connect your agent** covers Claude Code and Codex. Antigravity gets the plugin synced automatically (when session alerts' configure-agents option is on; Unix). Cursor is not registered | Say that |
| StackedStore "new on `main`" / "every worktree" | Shipped in `v0.2.0-beta.1`; covers the worktrees Waylode creates for agents (MCP default is a copy) | Claim 1 wording |
| 77 or 87 MCP tools; "330+" native commands | 66 tools (55 `waylode_*` + 11 `devmap_*`; `gitpulse_*` in the beta), 4 prompts, 12 resources; 376 native commands at `HEAD`. 77 and 87 are working-tree only | Use 66 and 376 |
| Beta installs as `Waylode.app` with `waylode-mcp` | `v0.2.0-beta.1` ships as `GitPulse.app` with `gitpulse-mcp`, `gitpulse-hook`, `gitpulse-ptyd`, `gitpulsed` | Say "beta.1 still uses the pre-rename names" |
| 9-step tour; Help or Settings "Privacy & Permissions" | Working tree only. At `HEAD` and the tag the walkthrough has 6 steps, replayed from Settings → Appearance → Guided walkthrough | Drop the 9-step and Privacy & Permissions claims |
| Blast radius reports "unattributed lines" | It flags unattributed calls (`walk_incomplete`); per-line reporting is not at `HEAD` | Say "unattributed calls" |
| Windows "supported" | Release builds include a process scan, untested. macOS is the only tested platform | Honesty lines below |
| Labs gates BYOK runners, the secrets vault and Jira/Trello | The pricing plan puts those in free Primary, but none of them exists at HEAD (no Jira, Trello, vault or runner code). Labs is device sync and team features. Remote execution: only Mavi SSH threads (Claude Code) exist in this release | Call them planned, never shipped |
| Wiki "no Waylode server" | "None by default"; an opt-in relay exists | Say that |
| "11 macOS wallpapers"; `cloud_vms` | 11 built-in wallpapers; `cloud_vms` has no code anywhere | Drop `cloud_vms` |
| "10 worktrees cost 1.8 MB"; "Run 8 agents"; "Six builds" | One manual measurement of one cloned `target`; no source for 8 or 6 | Scoped the 1.8 MB figure; dropped the counts |
| Conductor Cloud "shut down `2026-11-20`" | Conductor's v0.94.2 changelog (`2026-11-13`) says it isn't shutting down; the farewell page is gone | Removed from every doc; the migration guide no longer rests on a shutdown |
| Claude Code: A2A ✅ "Agent Teams mailbox (Claude-only)" | Also cross-session messaging between your own Claude Code sessions, including other machines and cloud | ✅ "Claude Code sessions only" |
| Agents filing follow-up tasks was "not found" | The Vibe Kanban MCP server has issue tools; Beads is an agent-first issue tracker | Claim 3 above: verification-gated `done`, built in |
| Merge train "not found in the 18 products" | GitHub, Graphite and Mergify run hosted merge queues for PRs | Claim 4 above: local, pre-push batch landing of agent worktrees |
| "Whale Song" read as the A2A protocol | A2A is an open Linux Foundation protocol for agent-to-agent delegation | Add once: "Whale Song is a local peer bus between agents on your machine. It does not implement the A2A protocol." |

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
- *Your agents, in one pod.*
- *Sonic sees the code. Song lets agents talk. Pod shows who is where.*

**Short pitch**
> Waylode (also called "Whale") is a free, local-first workspace for running many coding agents at once. It maps
> the code, flags likely collisions between agents, keeps your laptop responsive and lands the work.

**Long pitch**
> Waylode, also called Whale, is the open-source command centre for parallel coding agents. Its code graph
> (*Whale Sonic*) shows any agent that asks the blast radius of an edit across the worktrees Waylode creates for agents. Its peer bus
> (*Whale Song*) lets Claude Code, Antigravity, Codex and Manvi-managed runs message each other, and it can warn before their edits meet.
> Then it lands several branches in one atomic update (CLI on `main`; batch UI and MCP tool coming in 0.2.0; the combined result is not re-tested), while the load governor keeps the laptop responsive.

**Feature cards (website)**

| Card | Headline | Body | Proof |
|---|---|---|---|
| *Whale Sonic* · DevMap | Know what breaks before you edit | One code graph shared by the worktrees Waylode creates for agents, with each worktree's changes layered on top. Blast radius, affected tests, regression suspects. | `devmap_impact`, `waylode_codeintel_suspects` |
| *Whale Song* · A2A Peer Bus | Agents that talk, across vendors | Claude Code, Antigravity, Codex and Manvi-managed runs message each other and claim files. Claude Code and Antigravity sessions Waylode launched get messages delivered live; managed runs get them through Manvi; Codex reads them with `waylode_agent_inbox`. Agents can ask the radar whether their edits meet another agent's in the same file or in the call graph. In Claude Code, a hook asks before an edit to a file another worktree has changed (the edit hook covers Claude Code only; A2A covers Claude Code, Antigravity, Codex and Manvi-managed runs). | `waylode_agent_*`, `waylode_worktree_radar` |
| *Whale Pod* · Fleet & Agents | See the agents you didn't start | Live Claude Code, Codex, Antigravity (CLI and IDE), DevCouncil and Manvi sessions, including ones you didn't start (not Grok or Cursor), nested by parent, beside a grid of every repository. | `waylode_sessions`, `⌘⇧A`, `⌘⇧F` |
| *Whale Tide* · Load Governor | Parallel builds, no beachball | By default Waylode refuses to start another agent (it does not queue it) on memory pressure, swap, compressor or low disk; you can admit it anyway. It queues heavy cargo/go builds for a slot. On `main` (not beta.1), pressure relief also lowers the priority of agent trees and pauses the heaviest build subtree of a session Waylode launched. | **Admit anyway** in Health; Health → Host relief |
| *Whale Migration* · Land Queue | Land several branches in one update | Several agent branches are trial-merged together in Git's object store and landed in one atomic update, all before you push. CLI on `main`; batch UI and MCP tool coming in 0.2.0. The combined result is not re-tested. | `waylode-worktree land-batch` |
| *Whale Baleen* · Manvi guards | Filter what Claude Code runs | In Claude Code, every shell command gets one of eight verdicts (Antigravity, Codex, Grok and Cursor run without it). Repository trust is granted only from the desktop, and the commits and pushes Waylode makes are checked for secrets. A per-repository review gate can hold an agent attempt's commits until a person records a review. | `refs/gitpulse/ops/` undo snapshots |
| *Whale Bubble Net* · Task board | Agents add to your board | Agents file follow-up tasks you can launch from a card. "Done" waits for verification on the current commit. | `waylode_add_task`, `waylode_complete_task` |

**Narration line (video)**
> "Waylode — also called Whale — gives your agents three senses: Sonic to see the code, Song to talk to each
> other, and Pod so you can see the agents it detects in one place."

**Honesty lines to keep next to any claim**
- Tested on macOS only. Windows and Linux builds are produced by CI but have not been tested.
- "Not found" means not found in the pages we read on the date given, not "no other product has it".
- Waylode is not an editor. In this release it has no cloud agents and no phone app; Conductor has both (Conductor Cloud and an iOS app).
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
| Sourcegraph MCP / Amp | ✅ SCIP | ◐ single-hop `find_references` | ? | ? | ✅ MCP |
| Claude Code | ◐ LSP via plugins | ◐ references, call hierarchy | ? | ? | n/a |
| JetBrains MCP / Junie / Air | ✅ IDE PSI index | ◐ `analyze_calls` | ◐ run configurations | ? | ✅ MCP |
| Kiro | ✅ Tree-sitter + optional LSP | ❌ no call hierarchy | ? | ? | ? |
| GitHub Copilot (VS Code) | ✅ semantic index + Usages | ◐ `#usages` (refs and implementations only) | ? (no affected tests found) | ? | ? |
| Serena | ✅ LSP | ◐ referencing symbols | ❌ | ? | ✅ MCP |
| Greptile | ✅ graph | ✅ review-time impact | ◐ | ? | ◐ review-focused MCP |
| codebase-memory-mcp | ✅ Tree-sitter graph + own type resolution | ✅ `detect_changes` | ◐ `scope: "tests"` (experimental, C/C++ harnesses) | ◐ worktrees indexed as separate projects | ✅ MCP |
| CodeGraph (colbymchenry) | ✅ Tree-sitter, SQLite | ✅ `codegraph_impact` (opt-in MCP tool) | ◐ `codegraph affected` (CLI, import-based) | ❌ warns when a worktree borrows the main checkout's index | ✅ MCP |
| Zed, Google Antigravity | ? | ? | ? | ? | ? |

### Multi-agent coordination

| Product | Agent ↔ agent messages | Claims / collision warning | Sees sessions it did not launch | Board; agents add tasks | Merge queue | Load-aware |
|---|---|---|---|---|---|---|
| MCP Agent Mail | ✅ cross-vendor (Claude Code, Codex, Gemini, Copilot CLI) | ◐ advisory glob leases + commit hook (paths only) | ◐ registered agents | ◐ pairs with Beads | ? | ? |
| Claude Code | ✅ Claude Code sessions only | ❌ task-claim lock only; docs warn same-file edits overwrite | ◐ its own sessions only (not bare mode) | ◐ task list, no board | ? | ◐ stops idle sessions under low memory |
| Google Antigravity | ✅ Google agents only | ❌ none described | ? | ◐ `/tasks` is shell work | ? | ? |
| Warp (Oz) | ✅ parent/child | ? | ◐ CLI agents run in its terminal | ? | ? | ? |
| OpenAI Codex | ? multi-agent v2 messaging appears only in changelog PRs; subagents report to parent | ❌ docs warn of conflicts | ? | ? | ? | ◐ thread cap (`agents.max_concurrent_threads_per_session`) |
| GitHub Copilot Agent HQ | ? | ◐ one-click conflict resolution | ◐ across GitHub surfaces | ◐ assign to several vendors | ? | ? |
| Windsurf 2.0 | ? | ? | ? | ◐ Agent Command Center (human-facing) | ? | ? |
| Vibe Kanban | ? | ? | ? | ✅ board; MCP server with issue tools; community-maintained since 2026-04-10 | ? | ? |
| Beads | ? | ? | ? | ◐ agent-first issue tracker, no board found | ? | ? |
| GitHub merge queue, Graphite, Mergify | n/a | n/a | n/a | n/a | ✅ hosted, for PRs after push (Graphite and Mergify stack-aware) | n/a |
| Superset / Paradev | ◐ via CLI/MCP | ❌ docs: changes can still conflict | ? | ◐ Linear intake | ? | ? |
| Sculptor | ? | ◐ flags merge conflicts (method not stated) | ? | ? | ? | ? |
| GitKraken Desktop | ? | ◐ branch/worktree name checks only | ✅ outside sessions, 6 vendors (Nov 2026) | ◐ Launchpad | ? | ? |
| T3 Code | ◐ outside agents message threads over MCP | ? | ? | ◐ thread sidebar | ? | ◐ agents deprioritised on Linux, no admission |
| Conductor | ✅ cross-vendor: Claude Code, Codex, Cursor or OpenCode agents start and message other agents' chats (v0.95.0, 2026-11-16) | ? | ? | ◐ status-grouped sidebar (Backlog to Done); agents set workspace status (v0.95.0) | ? | ◐ resource-usage inspector; changelog implies a memory-pressure check on new chats (v0.96.0); no documented admission with a human override |
| Emdash, Nimbalyst, Claude Squad, container-use, Factory, Devin, Kilo Code | ? or isolation only | ? | ◐ Emdash: installed CLIs only | ◐ intake from trackers | ? | ? |

### Product updates added in the 2026-11-28 re-audit

Re-audited 2026-11-28 against `03c546fdc` and `v0.2.0-beta.1`. These come from the re-audit's reading of the
changelogs and docs named in each row, not reopened by hand in this pass.

| Product | Update | Date / version | Source |
|---|---|---|---|
| Conductor | Cross-vendor agent chats: Claude Code, Codex, Cursor or OpenCode agents start and message other agents' chats | v0.95.0, 2026-11-16 | [changelog](https://www.conductor.build/changelog) |
| Conductor | "Conductor MCP" server | v0.82.0, 2026-08-20 | same |
| Conductor | Conductor Cloud (v0.78.0); v0.94.2 says it isn't shutting down | 2026-11-13 | same |
| Conductor | iOS app (v0.90.0); runtime is Electron since v0.95.0 (Tauri before); multi-repo experimental (v0.101.0); resource-usage inspector and a memory-pressure check implied for new chats (v0.96.0); status-grouped sidebar, agents set workspace status (v0.95.0) | see rows | same |
| OpenAI Codex app | Linux preview (2026-08-11); multi-folder projects (2026-07-30); thread cap `agents.max_concurrent_threads_per_session`; `codex mcp-server` removed (2026-09-05); agent-to-agent messaging seen only in changelog PRs | as listed | [Codex changelog](https://learn.chatgpt.com/docs/changelog) |
| Claude Code | Git GUI is partial: the Desktop app has a diff view with line comments and PR + CI status. "Agent View" lists its own sessions, not bare mode | 2026-11 | [Desktop docs](https://code.claude.com/docs/en/desktop) |
| VS Code | Code graph is partial: `#usages` gives references and implementations, no affected tests. Codex in the Agents window needs the experimental Agent Host; the extension-based Codex runs in the Chat view | 2026-11 | [workspace context](https://code.visualstudio.com/docs/copilot/reference/workspace-context) |
| T3 Code | An Electron app (no longer "early"); Actions: PRs and CI checks (◐); PTY: persistent scrollback and a background service (◐); agents deprioritised on Linux, no admission | 2026-11 | project docs and source |
| Warp | Code Review panel (no commit graph found); CLI agents run in its terminal (◐ unlaunched detection) | 2026-11 | [Warp docs](https://docs.warp.dev/agent-platform/cloud-agents/orchestration/multi-agent-runs/) |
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
  - [Augment Context Engine MCP](https://docs.augmentcode.com/context-services/mcp/overview) ([GA changelog](https://www.augmentcode.com/changelog/context-engine-mcp-in-ga))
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

Second-audit corrections taken from an auditor's reading, not reopened by hand: Agent Mail's licence rider, codebase-memory-mcp's experimental C/C++ test selection, CodeGraph's opt-in MCP impact tool, Claude Code's LSP call hierarchy, Tower's seven PR hosts, and the VS Code harness page.

Sourced in the re-audit: the Electron runtime cells (see "Electron evidence" above). Conductor now has an MCP server (v0.82.0), so its "no MCP server mode found" cell is withdrawn. Still unsourced: the "no MCP server mode found" cells for VS Code and Cursor beyond the pages read.

From search results only, not opened:
- the Vibe Kanban MCP server's tool scope
- the Graphite and Mergify merge queues
- Beads (its page summary was empty; its role as an agent-first tracker comes from its tagline and the Agent Mail docs)

The other cells come from research agents' reading of the linked pages.
