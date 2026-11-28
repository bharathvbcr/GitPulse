# Waylode launch plan: video, slides, docs and screenshots

Originally drafted 2026-11-17 and refreshed **2026-11-27** against `main` (`HEAD` `33c6e0862`, ahead of the
[`v0.2.0-beta.1`](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) pre-release).
This is the plan. The deck, the video and final recording pass come after the recording gate in §10.

Every feature row below carries a status. Only **Shipped** rows, plus the **In flight** rows listed
in §10 as "must land before recording", may appear on screen.

| Status | Meaning |
|---|---|
| **Shipped** | Committed on `main` at `33c6e0862` (`HEAD`), with source evidence |
| **In flight** | Exists only as uncommitted work in the dirty working tree or on an unmerged branch (`feat/a2a-enhance`) |
| **Not found** | Asked for or documented, but no code was found |

Evidence came from code/git audits against `HEAD` (`33c6e0862`), live competitor verification on `2026-11-27`, and contract checks. Nobody has recorded the final walkthrough against `HEAD` yet. The rehearsal in §10 is where each demo path gets confirmed.

---

## 1. Positioning

### The one-liner

> **Waylode — also called "Whale" out loud — is the free, local-first command centre for agentic coding.** It runs Claude Code, Codex
> and other agents side by side across all your repositories. Each agent gets its own worktree, a
> policy guard and a stacked code map (*Whale Sonic*), and the Host-Load Governor keeps the laptop responsive. Every git tool
> you need sits in the same window.

### The core idea: a workspace, not a chat window

> **Waylode is built for the agentic era. It gives the same information and the same tools to the
> people and to the agents doing the work.** Most agent apps are organised around a chat transcript:
> one agent, one conversation, and you scroll to find out what happened. Waylode is organised around
> the work itself: repositories, worktrees, tasks, sessions, code and machine load. It shows that state
> to you in the UI, and to your agents through the same facts over MCP (83 tools: 72 `waylode_*` + 11 `devmap_*`, or 72 with `WAYLODE_MCP_NO_DEVMAP=1`, plus 4 prompts and 12 resource facets).

Show this as a two-column contrast, on slide 4 and in the 0:20–0:45 part of the video:

| Chat-centred agent apps | Waylode |
|---|---|
| One transcript per agent; history is scroll-back | One live map of every repo, worktree, task and session (*Whale Pod*) |
| The agent sees the code it opened | Agents query the stacked code graph, collisions, tasks and load (`waylode_insights`, `devmap_*`) |
| Agents work alone | Agents claim files, message peers cross-vendor (*Whale Song*) and file tasks for each other |
| You read what the agent says it did | You see what it actually changed: WAL ledger, provenance, turn checkpoints, ODB proposals, diffs |
| The machine is invisible | The Host-Load Governor shows the machine's state and acts on it |

Wording rule: say "chat-centred" or "built around a transcript", not "they are just chat tools".
The comparison slide names the real strengths of each product, and an unfair line undercuts it.

### Why it exists when Claude Code, T3 Code, VS Code and Cursor do

Those tools are **agents, or editors that host agents**. Waylode is the **layer above them**. It
does not replace Claude Code or Codex; it launches them, watches them, guards them and lands their
work. The pitch is about what happens when you run five agents across three repositories at once:

1. **You lose the map.** Which agent is in which repo and worktree, and which one is waiting for you?
   Waylode shows every live session, including ones it did not launch, in one tree.
2. **Agents collide.** Two agents edit the same file in different worktrees. Waylode's collision radar
   and claims warn before the merge does, and agents can message each other through the peer inbox.
3. **Agents do damage.** They run commands outside their checkout, commit secrets, or force a reset.
   Manvi's command gate, per-repository trust, the secret gate and pre-operation undo snapshots cover this.
4. **Agents don't know the code.** DevMap gives them, and you, the blast radius and the affected tests
   for a change.
5. **The laptop melts.** Six `cargo build`s at once leaves you a beachball. The load scheduler admits,
   queues or sheds heavy work by host pressure.
6. **You still need git.** You still need the graph, the branch stack tree, diffs, conflicts, reflog,
   PRs and Actions. They are in the same window, not a second app.

### The claim, worded so it holds

Compare capabilities, never prices: every agent needs its own plan or API key whichever workspace runs
it, so "free next to paid" is not a fair comparison. Use this instead:

> **No other agentic workspace we found puts a full git client, a code graph, agent guards, a load
> scheduler, a task board agents write to, and agent-to-agent messaging in one app.**
>
> Lead with the four capabilities none of the ten researched products showed: cross-agent file
> collision warnings, agents filing follow-up tasks, code-graph impact and affected tests, and
> load-aware scheduling.

The comparison table in §2 is what backs this sentence. Until the uniqueness rows are verified per
product (§2, "Before publishing"), the deck says "we have not found another…", not "no other…".

### "Agentic era" framing

Every tool before this assumed one person, one checkout and one terminal. Waylode assumes many
agents, many worktrees and many repositories, with a person supervising. That is the core message.

---

## 2. Comparison table (Verified 2026-11-27)

Legend: ✅ stated by the official source · ◐ partial (the limit is named) · ❌ the source says no / absent from docs ·
**?** not found in the pages read. A ? is **not** a no.

| Capability | **Waylode** (`HEAD`) | Claude Code | T3 Code | VS Code (Copilot) | Cursor | Conductor | Codex app |
|---|---|---|---|---|---|---|---|
| App runtime | **Rust + system webview (Tauri 2)** | CLI + **Electron** (Claude Desktop) | **Electron** + local server | **Electron** | **Electron** (VS Code fork) | **Electron** + local Rust server | **Electron** + bundled core |
| Platforms | macOS tested (Win/Linux CI built, untested) | macOS, Win, Linux | macOS, Win, Linux, web, mobile | macOS, Win, Linux, Web | macOS, Win, Linux | macOS only (Cloud shut down `2026-11-20`) | macOS, Win, Linux preview |
| Many repos in one window | ✅ tabs (1,000), stacks, Fleet | ◐ Agent View (background only) | ◐ single-root per project | ✅ multi-root | ◐ multi-root (worktrees disabled in multi-root) | ✅ | ◐ threads per repo |
| Parallel agents in worktrees | ✅ APFS CoW caches, `StackedStore` DevMap | ✅ `--worktree` | ✅ per-thread + handoff | ✅ | ✅ (single-root) | ✅ | ✅ |
| Multi-vendor agents | ✅ Claude, Codex, Manvi, Grok, Antigravity, shell | ❌ Claude only | ✅ widest (ACP/adapters) | ✅ Copilot, Claude, Codex | ❌ Cursor loop only | ✅ Claude, Codex, Cursor, OpenCode | ❌ OpenAI only |
| Detects unlaunched agents | ✅ process scan + registry | ◐ background sessions only | ? | ◐ extension-hosted only | ❌ | ? | ? |
| Cross-agent file collision warning | ✅ 3-layer CSR/ODB radar, claims, guard hook | ◐ Agent Teams file lock (Claude-only) | ? (worktree isolation) | ❌ | ❌ | ❌ (warns in docs) | ❌ |
| A2A messaging | ✅ peer inbox, asks, lane bus (cross-vendor) | ✅ Agent Teams mailbox (Claude-only) | ❌ | ❌ | ❌ (parent→subagent only) | ◐ chaining/multiplayer | ❌ |
| Task board launching agents | ✅ 5-col cross-repo Kanban | ❌ Agent Teams file task list | ◐ Thread Sidebar inbox | ❌ | ❌ | ❌ | ◐ Automations + Triage inbox |
| Agents file follow-up tasks | ✅ `waylode_add_task` (dup-gated) | ? | ? | ◐ external MCP trackers only | ❌ | ? | ? |
| Command / policy guard | ✅ Manvi 8-status gate + desktop trust | ✅ hooks + permissions | ◐ approval prompts | ◐ tool/terminal approvals | ◐ allowlists / hooks | ◐ human approvals | ◐ OS sandbox + approvals |
| Code graph impact / affected tests | ✅ DevMap AST graph + suspects | ❌ | ❌ | ❌ (search/embeddings) | ❌ (`Instant Grep` + embeddings) | ❌ | ❌ |
| Load-aware scheduling | ✅ memory-pressure governor + build slots | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Full Git GUI | ✅ graph, blame, conflicts, reflog, `git replay` stacks, Land Queue | ❌ | ◐ diff, commit, PR | ◐ source control graph (full via GitLens) | ❌ (no graph/reflog) | ◐ diff, PR | ◐ diffs, PR review |
| GitHub PRs / Actions | ✅ PRs + Actions | ◐ | ◐ PRs; Actions ? | ◐ via extensions | ◐ Cloud Agent PRs | ◐ | ◐ |
| Terminal with splits and persistent sessions | ✅ `waylode-ptyd` (Unix) | ◐ | ? | ◐ shell reconnect | ❌ | ◐ | ◐ |
| MCP server exposed to agents | ✅ 83 tools (`72 waylode_*` + `11 devmap_*`) | ✅ `claude mcp serve` | ✅ `/mcp` endpoint | ❌ MCP client only | ❌ MCP client only | ❌ MCP client only | ❌ MCP client only |
| Telemetry posture | Local-first (no analytics dep added; network audit pending) | ◐ opt-out (`DISABLE_TELEMETRY=1`) | ◐ Axiom/analytics opt-out | ◐ opt-out + OTel opt-in | ◐ Privacy Mode / OTLP | ◐ PostHog | ◐ OTel configurable |
| Cloud / remote execution | Not in this release | ✅ Managed Agents / remote | ✅ T3 Connect / LAN / Tailscale | ◐ SSH, Dev Tunnels, GH agent | ✅ Cloud VMs | **Shut down `2026-11-20`** (Meta acquisition) | ✅ Cloud tasks + SSH |

### Editors, terminals and git clients (Verified 2026-11-27)

| Capability | **Waylode** (`HEAD`) | Zed | Warp | GitKraken Desktop | Tower |
|---|---|---|---|---|---|
| Category / Runtime | Native ADE + Git GUI (**Rust + Tauri 2**) | Native editor (**Rust + GPUI**) | Native terminal (**Rust**) | Git GUI + Agents (**Electron**) | Native Git GUI (**Swift/AppKit, Win native**) |
| Many repos / Worktrees | ✅ / ✅ | ✅ / ✅ (per-thread) | ◐ / ✅ (Codebase Context) | ◐ / ✅ (1 per session) | ◐ / ◐ (human-driven) |
| Multi-vendor / Unlaunched detect | ✅ / ✅ | ✅ (ACP) / ◐ (imports) | ✅ / ❌ | ✅ / ◐ | ◐ (commit msg CLIs) / ❌ |
| Collision radar / A2A / Agent board | ✅ / ✅ / ✅ | ❌ / ❌ / ❌ | ❌ / ◐ (subagents) / ❌ | ◐ (branch/PR only) / ❌ / ◐ (Launchpad) | ❌ / ❌ / ❌ |
| Command guard / Code graph / Load sched. | ✅ / ✅ / ✅ | ✅ (`tool_permissions`) / ❌ / ❌ | ◐ (profiles) / ◐ (context index) / ❌ | ◐ (Allow/Deny) / ❌ / ❌ | ❌ / ❌ / ❌ |
| Full Git GUI / PRs & Actions | ✅ / ✅ both | ◐ / ◐ links | ❌ / ◐ Oz PRs | ✅ / ✅ both | ✅ / ✅ PRs (Actions ❌) |
| MCP server for agents | ✅ 83 tools | ❌ client only | ❌ client only | ✅ (14 primary in `mcp.so` snapshots / 22+ cited) | ❌ (`gittower` CLI + skill) |

**What this changes in the pitch:**
- Waylode is **not** the only app with agent guards (Zed, GitKraken, Claude Code, Kiro), with worktree agents (Zed,
  GitKraken, Cursor, VS Code, Claude Code, Windsurf, Worktrunk) or with an MCP server (GitKraken, Claude Code, T3 Code).
- Acknowledge **Worktrunk (`max-sixty/worktrunk`)** honestly as a Rust CLI that already does APFS `clonefile`/CoW worktree dependency caching and lifecycle hooks; Waylode combines CoW caches with a desktop ADE, `StackedStore` DevMap graphs, a host-load governor, and an AIMD pure-ODB merge train.
- The rows where **none of the ten primary researched products showed the capability** are 3-layer cross-agent file collision
  warnings, agents filing follow-up tasks on a board, AST code-graph impact and affected tests, and
  load-aware scheduling.
- Lead with those four, plus "all of it, in one native app, alongside a full git client and pure-ODB merge train."

**Sources (Verified `2026-11-27`):**
- **Claude Code:** [worktrees](https://code.claude.com/docs/en/worktrees), [agent teams](https://code.claude.com/docs/en/agent-teams), [mcp](https://code.claude.com/docs/en/mcp), [monitoring usage](https://code.claude.com/docs/en/monitoring-usage), [data usage](https://code.claude.com/docs/en/data-usage), [agent view](https://code.claude.com/docs/en/agent-view), [desktop](https://code.claude.com/docs/en/desktop)
- **T3 Code:** [GitHub](https://github.com/pingdotgg/t3code), [desktop guide](https://www.mintlify.com/pingdotgg/t3code/guides/desktop-app)
- **VS Code:** [agents overview](https://code.visualstudio.com/docs/copilot/agents/overview), [worktrees](https://code.visualstudio.com/docs/copilot/agents/worktrees), [mcp servers](https://code.visualstudio.com/docs/copilot/agent-customization/mcp-servers), [monitoring agents](https://code.visualstudio.com/docs/copilot/agents/guides/monitoring-agents), [telemetry](https://code.visualstudio.com/docs/configure/telemetry)
- **Cursor:** [agent](https://cursor.com/docs/agent), [worktrees](https://cursor.com/docs/configuration/worktrees), [mcp](https://cursor.com/docs/context/mcp), [opentelemetry export](https://cursor.com/docs/enterprise/opentelemetry-export), [cloud agents](https://cursor.com/help/ai-features/cloud-agents)
- **Conductor:** [farewell](https://www.conductor.build/farewell/), [changelog](https://www.conductor.build/changelog)
- **Codex app:** [introducing the codex app](https://openai.com/index/introducing-the-codex-app), [codex docs](https://developers.openai.com/codex), [codex cli](https://learn.chatgpt.com/codex/cli)
- **Zed:** [external agents](https://zed.dev/docs/ai/external-agents), [parallel agents](https://zed.dev/docs/ai/parallel-agents), [tool permissions](https://zed.dev/docs/ai/tool-permissions), [git](https://zed.dev/docs/git), [telemetry](https://zed.dev/docs/telemetry)
- **Warp:** [download](https://www.warp.dev/download), [agents](https://docs.warp.dev/agents/), [harnesses](https://docs.warp.dev/platform/harnesses/)
- **GitKraken:** [agents](https://help.gitkraken.com/gitkraken-desktop/agents/), [worktrees](https://help.gitkraken.com/gitkraken-desktop/worktrees/), [GitHub Actions](https://help.gitkraken.com/gitkraken-desktop/github-actions/), [terminal](https://help.gitkraken.com/gitkraken-desktop/terminal/), [MCP tools](https://help.gitkraken.com/mcp/MCP-tools-reference/), [CLI security](https://help.gitkraken.com/gitkraken-cli/gk-cli-security/), [Electron blog](https://gitkraken.com/blog/5-electron-apps)
- **Tower:** [features](https://www.git-tower.com/features/all-features), [worktrees](https://www.git-tower.com/features/worktrees), [PRs](https://www.git-tower.com/help/guides/pull-requests/working-with-pull-requests/windows), [CLI mac](https://www.git-tower.com/help/guides/integration/cli-tool/mac), [privacy](https://www.git-tower.com/legal/privacy-policy)
- **2026 Specialists:** [Worktrunk](https://github.com/max-sixty/worktrunk) ([worktrunk.dev](https://worktrunk.dev)), [Windsurf](https://windsurf.com/blog), [Antigravity](https://antigravity.google/docs), [Kiro](https://kiro.dev/docs), [Sourcegraph Amp](https://ampcode.com), [OpenCode](https://opencode.ai/docs), [Paradev](https://github.com/ParadevAI/Paradev), [Claude Squad](https://github.com/smtg-ai/claude-squad), [GitButler](https://gitbutler.com)

**Caveats:**
- No prices of other products are quoted: compare capabilities only.
- Kepler is a separate GitKraken product; don't credit its features to Desktop.

### Trade-offs: each product's drawbacks for multi-agent work

Every drawback below comes from the sources already cited in §2. Keep the wording factual. Each line
names a limit the product's own docs state, not an opinion.

| Product | Drawback for running many agents across many repos | Source |
|---|---|---|
| Claude Code | Claude only; Agent View is background-only; Agent Teams coordination stays within Claude | code.claude.com/docs/en/agent-view, /agent-teams |
| T3 Code | Electron app, early desktop build; threads rather than a Kanban board; git limited to diff, commit and PR; single-root per project | github.com/pingdotgg/t3code, mintlify.com/pingdotgg/t3code |
| VS Code | Codex-extension sessions don't appear in the Agents window; docs state a worktree "isn't a security boundary"; MCP client only | code.visualstudio.com/docs/copilot/agents/worktrees |
| Cursor | An editor first, not a cross-repo control plane; worktrees disabled in multi-root workspaces; MCP client only | cursor.com/docs/configuration/worktrees |
| Conductor | macOS only; joining Meta, with its Cloud product shut down `2026-11-20`; PostHog analytics; warns agents in one workspace can edit the same files | conductor.build/farewell/, /changelog |
| Codex app | OpenAI agents only; Linux in preview; MCP client only | openai.com/index/introducing-the-codex-app, developers.openai.com/codex |
| Zed | An editor; no commit graph found in its git docs; hosted AI and collaboration send server-side data | zed.dev/docs/git, /telemetry |
| Warp | A terminal, with no git GUI found; telemetry opt-out | docs.warp.dev/agents/, /platform/harnesses/ |
| GitKraken | Electron; collision checks cover branch and worktree names only, not files | help.gitkraken.com/gitkraken-desktop/ |
| Tower | No agent launching, task board or guards found; no GitHub Actions UI | git-tower.com/features/all-features |

Waylode's own limits go on the same slide. It is tested on macOS only, there are no cloud agents
in this release, it is not an editor, and Antigravity sessions get no `PreToolUse` command guard.

### Where the others are genuinely stronger (say this on a slide; it builds trust)

- **Worktrunk** is a focused Rust CLI that already handles APFS `clonefile`/CoW worktree dependency caches, lifecycle hooks, and port allocation cleanly in the terminal.
- **Zed** is a full editor with its own agent, edit prediction and real-time multiplayer.
- **Warp** has managed cloud agents (Oz) and scheduled or triggered automation.
- **GitKraken** has a mature git GUI, issue-tracker integration (Launchpad, Jira, Trello) and team/enterprise plans. Waylode's answer is the Labs issue-tracker integrations (§5, coming soon); until they ship, this stays a GitKraken strength.
- **Tower** is a long-polished git client with a PR manager across four hosts.

- **Claude Code / Codex** are the agents themselves. They have first-party depth, cloud sessions and
  scheduled routines that run with the laptop shut.
- **VS Code / Cursor** are editors: in-place editing, debugging and extensions. Cursor adds best-of-N
  and cloud VMs.
- **T3 Code** supports the most agent vendors and also runs on mobile and web.
- **Cloud products** win on always-on execution, shared sessions and team admin.

### Table verification status (`2026-11-27`)

All ten primary products plus nine 2026 specialists were re-verified against official sources on `2026-11-27`, including Conductor's `2026-11-20` Cloud shutdown and Worktrunk's APFS CoW CLI support. Cells remaining `?` mean the capability was not found in the pages read.

---

## 3. Every feature, by area

Demo locations come from code. Each one gets confirmed during rehearsal.

### 3.1 One workspace for every project
| Feature | Status | Where to show it |
|---|---|---|
| Repository tabs (up to 1,000 open) with collapsible groups | Shipped | Tab bar; `⌘O` / `⌘T`, `Ctrl+Tab` |
| Worktree tab stacks: every checkout of a repo in one tab with a switcher | Shipped | Open two worktrees of one repo |
| Fleet: a grid comparing repos on churn, sync and health | Shipped | `⌘⇧F` |
| Work rows: one row per place work is happening; blocked worktrees first | Shipped | Work → Overview |
| Global and saved-workspace task boards across repos | Shipped | Tasks button beside Fleet |
| Repository logos on tabs, with a picker | Shipped | Tab bar |
| File explorer docked in the sidebar or terminal | Shipped | Sidebar |

### 3.2 Agent control plane
| Feature | Status | Where to show it |
|---|---|---|
| Six launchers: Shell, Claude, Codex, Manvi, Grok, Antigravity (`agy`), plus a Browser tab | Shipped | Dock → new session type |
| Per-launcher default model, effort, advisor and commit model | Shipped | Settings → Agents |
| Live session detection (*Whale Pod*), including unlaunched sessions (Claude, Codex, Antigravity, DevCouncil, Manvi) | Shipped | Agents view, `waylode_sessions` |
| **Agent tree**: parent and child sessions nested, collapsible, filterable | Shipped | Agents view (`AgentsView.svelte`) |
| Worktree per agent: APFS `clonefile` `node_modules`/`target` caches (1.8 MB vs 26.7 GB cold build on Waylode), `.worktreeinclude`, `StackedStore` DevMap (`base.sqlite` + `delta.sqlite`) | Shipped | Work → Overview; `claude --worktree` |
| **Agent-to-agent communication (*Whale Song*)**: peer mailbox (`waylode_agent_register` / `_peers` / `_send` / `_inbox` / `_wait`), structured asks (`waylode_inbox_*`), lane bus, Send to agent | Shipped | Agent inbox; two agents coordinating |
| 3-layer CSR/ODB collision radar, file claims and `PreToolUse` collision guard hook | Shipped | Two agents editing one file |
| Follow agent: a split pane that follows the agent's file edits live | Shipped | Dock toolbar toggle |
| Turn checkpoints (`refs/gitpulse/turns/`) | Shipped (opt-in) | `waylode_turn_checkpoints` |
| Ledger and provenance: which session changed what, and how a commit landed | Shipped | `waylode_ledger_events`, `waylode_provenance`, `waylode_landed` |
| Merge-conflict prediction between worktrees, in a quarantine | Shipped | `waylode_merge_conflicts` |
| Notifications, attention inbox, menu-bar status glyph | Shipped | Menu bar; Settings → Layout |
| Managed runs that survive quit (hosted `manvi serve`) | Shipped (Unix) | Quit with an agent running |
| Mavi threads: structured Claude Code conversations (local or SSH) with inline approvals and per-turn diffs | Shipped | Mavi view |
| MCP server for agents: **83 tools** (`72 waylode_*` + `11 devmap_*`), **4 prompts**, **12 resource facets** (`waylode://`); plugins for Claude, Codex, Cursor and Antigravity | Shipped | Agent calling `waylode_insights` |
| Agents reading output from shells the user opened (`allow_agent_shell_reads`, opt-in) | Shipped | Settings |

### 3.3 Agent guards with Manvi
| Feature | Status | Note for the script |
|---|---|---|
| Command gate on every agent shell command (Allowed, Demoted, Granted, Widened, Degraded, Warned, Blocked, Unchecked) | Shipped | Don't say "5 verdicts"; the code has 8 statuses |
| Scope fences: refuses writes into another checkout (`sed -i`, `tee`, `rm`, `mv` …) | Shipped | Good live demo |
| Per-repository trust (`.git` path, inode, birth-time); only the desktop can grant it | Shipped | Trust prompt on first open |
| Secret gate on commit and push (`dc-redact`) | Shipped for commits Waylode makes | Don't claim it catches an agent's own `git commit` |
| Pre-operation undo snapshots (`refs/gitpulse/ops/`) with CAS-checked restore | Shipped | History → HEAD moves |
| Signal guard: agents cannot kill Waylode | Shipped | Mention only |
| Limits to state honestly | n/a | Antigravity has no PreToolUse guards; Labs runner sessions run ungated |

### 3.4 DevCouncil and DevMap code intelligence (*Whale Sonic*)
| Feature | Status | Where to show it |
|---|---|---|
| `StackedStore` across worktrees (`stack_lease.json` + sealed `base.sqlite` + lazy `delta.sqlite`) | Shipped | Worktree overlay sync |
| Map: navigator, files, symbols, subsystems, docs, doc graph, links | Shipped | Code → Map |
| Blast radius with rung filter and `unattributed`-line honesty | Shipped | History → Diff |
| Affected tests; CI:local scoped to them, failing closed to the full suite | Shipped | Work → Remote → CI:local |
| Regression suspects (backward outbound walk + line blame) | Shipped | History → Graph → Suspects |
| Confidence-tiered dead symbols (`0.9` vs `0.4`), clones, trace, workspace symbol search (`:` / `::` / `~`) | Shipped | Palette `:` / `::` |
| `devmap preview` (unsaved-edit impact) | Shipped via `devmap` CLI / `devmap mcp` | Note `waylode-mcp` is parser-free (`available: false`) |
| DevCouncil suite panel and installer | Shipped | Settings |
| Explorer search via `dcgrep` | Shipped (when `dcgrep` installed) | Code → Explorer |

### 3.5 Task board
| Feature | Status |
|---|---|
| Five columns (Backlog, Ready, In progress, Review, Done), swimlanes, WIP, filters, fills to 2,000 cards | Shipped |
| Cross-repo and saved-workspace boards | Shipped |
| Quick add, compose from notes, due dates, relations (blocks/depends), merge duplicates | Shipped |
| Manvi assist: refine, suggest, field locks | Shipped |
| **Launch an agent from a card**: model, effort and advisor per launch; one tracked attempt per run | Shipped |
| Verification chips; `waylode_complete_task(done)` needs a passed verification, otherwise the card goes to Review | Shipped |
| GitHub issue → task; archive dock | Shipped |
| Agents file tasks over MCP, with duplicate gating | Shipped |

**Why this board matters for agents.** Other agent apps keep work in threads, so a gap an agent notices
mid-run lives in a transcript and is lost when the thread scrolls away. T3 Code, for example, organises
threads in an inbox-style sidebar rather than a board. Waylode's board is a durable, shared work queue
that **agents write to as well as read from**:

- **Gaps become cards, not lost lines.** An agent that spots out-of-scope work files it with
  `waylode_add_task`, and it lands on your board for later. The board refuses a near-duplicate until
  the agent has reviewed the related cards (`reviewed_related`), and `expected_revision` protects
  concurrent edits. `waylode_import_tasks` turns a repo's `tasks/*.md` briefs into cards.
- **The board launches the agent.** Pick a card, choose an agent, model and effort, and it runs in its
  own worktree as a tracked attempt. The brief names the task, so the agent can read it back with
  `waylode_get_task`.
- **Done means verified.** `waylode_complete_task(done)` needs a passed verification on HEAD;
  otherwise the card moves to Review.
- **The board stays clean.** Duplicates merge (`waylode_merge_tasks`), and deletions carry a recorded reason.
- **It works across repositories.** Cross-repo and saved-workspace boards, relations (blocks/depends)
  and DAG launch readiness.

Positioning line: **"Your agents don't forget what they found. They put it on the board."**

### 3.6 Remote and GitHub
We read "Remote" two ways and cover both. The GitHub section ships today. Remote runners over ssh
are Labs (§5).

| Feature | Status |
|---|---|
| PRs: view, review, approve, merge, check out, open as a worktree, create | Shipped |
| Issues and issue → task | Shipped |
| Actions: workflows, runs, dispatch, rerun, cancel, timelines | Shipped |
| Releases and tag publishing with preflight | Shipped |
| Firebase App Hosting rollouts | Shipped |
| GitHub avatars on the graph | Shipped |
| Dependabot and code-scanning alerts | Shipped (Health) |

### 3.7 Git client
| Feature | Status |
|---|---|
| Commit graph with lane solving, avatars and hover cards | Shipped |
| **Branch stack tree**: stacked branches as a tree, `git replay` ODB restack parent-before-child with disjoint-dirty fast path & rollback | Shipped |
| **AIMD batched Land Queue**: `cmd_worktree_merge_batch` / `waylode-worktree land-batch` (`git merge-tree --stdin` + SQLite WAL FIFO tickets + CoW scratch verification) | Shipped |
| **Pure-ODB Conflict Proposals**: `refs/gitpulse/proposals/` with `ProposalSweeper` & `decide_land` safety gate | Shipped |
| Diff: split/unified, word diff, image diff, History rail, Shift-click range compare | Shipped |
| Hunk and line staging; commit composer; Apple Intelligence commit drafting on macOS | Shipped |
| 3-way conflict editor that leads Overview while a merge is parked | Shipped |
| HEAD moves (reflog) with undo | Shipped |
| Cherry-pick, revert, reset, interactive rebase, stash, remotes, submodules | Shipped |
| Branch and tag cleanup with tip backups and one-click restore | Shipped |

### 3.8 Files and code
| Feature | Status |
|---|---|
| File tree with git status, virtualized viewer, editing with compare-and-save | Shipped |
| Markdown via MarkDev; media and hex viewers | Shipped |
| Blame toggle with code-age timeline | Shipped |
| Repository-wide content search that reports capped or cancelled results | Shipped |

### 3.9 Insights
| Feature | Status |
|---|---|
| Pulse: heatmap, rhythm, punch card, code age, DORA, hotspots, knowledge map, period compare | Shipped |
| Coverage: 7 formats parsed (LCOV, Cobertura, Go, Istanbul, SimpleCov, JaCoCo, Clover) | Shipped |
| Health: **13 sections** (summary, plan, vulnerabilities, Dependabot, code scanning, secrets, issues, outdated packages, packages, code graph, dead code, terminal incidents, host load) | Shipped |
| Secrets scan in-process, with Kingfisher as an optional second opinion | Shipped |
| Storage and hygiene: commit-graph write, cache inventory, build cleaner | Shipped |

### 3.10 Load scheduler
| Feature | Status | Note |
|---|---|---|
| Memory-pressure governor: admits, queues or sheds agent launches; human "Admit anyway" | Shipped | Acts on memory pressure only |
| Heavy-command gate in the hook; shared spawn budget for git; Darwin `PRIO_DARWIN_PROCESS` background QoS band | Shipped | |
| Build leases: slots and a queue for heavy builds; the wrapper on the agent's PATH; queue position on the terminal pill | Shipped | |
| Idle agent sessions classified, and parked with one click (reopen mark kept) | Shipped (Health) | |
| Resource profile sizing GPU contexts and caches to the machine | Shipped | |
| Host load section in Health (build slots, idle sessions); pressure dot in the status bar | Shipped | |
| Live CPU/GPU/memory/thermal strip with a graph popover | Shipped | |

### 3.11 Terminal for power users
| Feature | Status |
|---|---|
| Dock beneath every view (`` Ctrl+` ``), per repository, expandable | Shipped |
| Tabs; **nested splits** (rows and columns, up to 8 panes); tab and session search; Find; text size | Shipped |
| **Split groups** of panes | Shipped |
| Sessions grouped by repository in the session list | Shipped |
| Sessions that survive reload and app quit (`waylode-ptyd`, protocol 5), with transcript recovery, prompt detection (`needs_input`), and resume | Shipped (Unix) |
| WebGL rendering, synchronized output, Unicode 11 | Shipped |
| Command blocks (OSC 133) | Shipped |
| Browser pane for localhost dev servers, which agents can open | Shipped (macOS) |
| Status-bar terminal pill; shortcut guide | Shipped |
| Select-to-copy, OSC 52, "Copy last command output", "Run in new split shell" | Shipped |
| Launcher icons and per-tab counts | Shipped |

### 3.12 Customization
| Feature | Status |
|---|---|
| **21 theme presets** (4 Cobalt Way-Arc brand presets + Standard, Developer, Sci-fi), My themes (24), import/export | Shipped |
| 11 macOS wallpapers plus your own image; glass appearance | Shipped |
| Wallpaper motion (opt-in) | Shipped |
| Command palette with 8 modes (`>` `/` `%` `#` `@` `:` `::` `?`) | Shipped |
| 9 settings sections with search; status bar full, minimal or hidden | Shipped |
| 9-step Interactive Walkthrough and Privacy & Permissions panel | Shipped |
| User-defined keyboard shortcuts | Planned |

### 3.13 Platform
**Tested on macOS only. Windows and Linux builds are produced in CI but have not been tested.** Say
exactly this everywhere until each platform has a recorded test pass. Never call Windows or Linux
"supported" before then. Record and screenshot on macOS only. macOS builds are ad-hoc signed (not notarized),
and Windows builds are unsigned. Release CI builds five targets: macOS universal, Linux x64/arm64 and
Windows x64/arm64. On Windows without a process scan, some live agent sessions show as unknown
rather than zero. There are
five core binaries (`waylode`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`, `wayloded`, plus standalone `waylode-worktree` and `waylode-rustc`, with legacy `gitpulse*` compatibility links). No analytics dependency is added in `Cargo.toml` or `package.json`, though no
one has audited all network calls—so say "local-first; no analytics dependency added" rather than claiming "zero telemetry".

### Metrics allowed on slides, the site and in the video

**Rule:** a number goes public only if it has a source in this table. Benchmarks, timings and test
counts are excluded until a committed benchmark or a run shows them. That rules out the old
"100K commits at 60/120 FPS" claim, the "~1.2 s DevMap seeding" figure from the release notes, and the
Labs test counts (those were grep counts, not test results).

| Metric | Value | Evidence (`HEAD` `33c6e0862`) |
|---|---|---|
| MCP tools for agents | 83 (72 `waylode_*` + 11 `devmap_*`) | Key count of `src-tauri/src/mcp/tool_input_schemas.snapshot.json` |
| MCP prompts / resource facets | 4 / 12 | `src-tauri/src/mcp/prompts.rs`, `resources.rs` |
| Native commands | 330+ (376 on `HEAD`) | `generate_handler!` in `src-tauri/src/lib.rs` |
| Views and sections | 5 and 11 | `src/lib/views/viewRegistry.ts` |
| Launchers | 6 (Claude, Codex, Manvi, Grok, Antigravity, shell) + Browser (macOS) | `src/lib/terminal/tabs.ts:15` |
| Theme presets / wallpapers | 21 / 11 | `src/lib/ui/appearance/presets.ts`, `backdrops.ts` |
| Palette modes | 8 (`>`, `/`, `%`, `#`, `@`, `:`, `::`, `?`) | `src/lib/palette/modes.ts` |
| Coverage formats parsed | 7 (8 enum variants; `.coverage` detected-only) | `src-tauri/src/analyzer/coverage.rs` parser dispatch |
| Health sections | 13 | `src/lib/health/sections.ts` |
| Task board capacity | 2,000 cards per board fill | `fillBoard` / `MAX_CANDIDATES` |
| Open repository tabs / watched pool | up to 1,000 / 24 watched (32 native) | `src/lib/repos/tabModel.ts`, `watchPool.ts`, `watcher/mod.rs` |
| CoW target cache footprint (Waylode repo) | 1.8 MB private bytes out of 66 GB logical (vs 26.7 GB cold build) | `docs/REPOSITORY_HYGIENE.md:298-299` |
| Lane solve on 100,000 commits | ~41 ms (assembly ~58 ms) | `docs/PERFORMANCE.md:1367,1379`. Usable only with "lane solve" in the wording; never as a frame rate |

Recount every row on the release commit and update the table before publishing.

### "Light": architecture only

**Decision (2026-11-17): no app-versus-app footprint comparison.** The benchmark was dropped before
its counted runs. Say only the sourced architecture line: "A native Rust core on the system webview,
with no bundled Chromium." The sources are `src-tauri/` and `tauri.conf.json` for Waylode, and the
GitKraken blog and T3 Code desktop docs for their Electron builds. Publish no size, RAM or "N× lighter"
figure, for Waylode or for anyone else.

---

## 4. Coming improvements

These are roadmap slides only. Never present them as shipped.

**Landing next (code exists, uncommitted or on a branch)**
- Terminal split groups, a docked explorer sidebar, copy actions, launcher icons and tab counts
- Live host-load strip (CPU, GPU, memory, thermal) with a graph popover
- Repository logos, wallpaper motion, refreshed app icon
- `dcgrep` search in the explorer
- Opt-in agent reads of user shells

**Planned (on the task board)**
- Load governor stages 3–4: a pressure verdict in the command gate, and a load line in the session brief
- Cross-repo execution queue, two-way GitHub issue sync, DAG task planning
- Notifications on Windows/Linux; CI and due-date reminders
- Browser pane M3/M4: element-to-source mapping, then a Chromium driver
- Customizable shortcuts and i18n groundwork
- "Ask Manvi to organise the board"
- Posting `devcouncil verify` results to GitHub
- Windows and Linux test passes, so each can move from "built" to "tested"
- Windows CI green; an 8-hour soak test; notarized macOS builds

**Ideas**
- "Fork a lane"
- Feeding an earlier attempt's outcome into the next brief

---

## 5. Waylode Labs (future paid features)

**Superseded on 2026-11-23 by the Labs plan in the private Labs repository**, which is the canonical split. In
summary:

- **Primary (free):** GitHub sign-in, with Google sign-in planned but not built. Everything
  local: vault, snapshot import, email, Jira/Trello sources. **BYOK** compute: remote runners,
  cloud VMs, and future CI on the user's own machines or cloud account.
- **Labs (paid, relay-backed):** **Labs Geek** (individual) is device sync, settings sync and
  limited task sharing. **Labs Geek Squad** (team) adds the team kill switch, team presence and
  full task sharing. **Enterprise** adds policy bundles and audit export.

What changed from 2026-11-17:

- Hosted runners, previously "Paid (future)", are now BYOK and free.
- Jira/Trello, previously "Paid", are now in free Primary, because they run on the user's own
  credentials.
- Pro/Team are renamed Geek/Geek Squad (display names only; the relay keeps the `pro`/`team` ids).

Facts on this section's old table that are now stale:

- No `cloud-labs` Cargo feature exists there. Gating is per feature, by sign-in and relay tier.
- Team presence is built, not "design only".

Paid features still need the relay, the account and an external crypto review before launch.

**How to present Labs:** one slide, labelled "Labs preview — not in this release". In the video, a
10-second teaser at most, showing only screens from a Labs build that was actually recorded. Never
demo sync, the vault or the kill switch as shipped; the branch's own docs require external crypto
review first.

---

## 6. Demo videos

### The two videos (your decisions, 2026-11-17)

| | **Short** | **Long** |
|---|---|---|
| Length | 75 s | about 8 min |
| Purpose | Social, website hero, README | YouTube, launch post, docs |
| Structure | Hook → five beats → CTA (script below) | 14 scenes (table below) |
| Voice | TTS added later by you (Google or Grok), from the narration text below | Same |
| Captions | Burned in, matching the narration | Burned in, matching the narration |
| Build | **Recorded only after the in-flight features are committed and merged** | Same |

**What I deliver for each video:**
- a silent edited cut (1080p, 60 fps H.264) with burned-in captions;
- a timecoded narration file (plain text, one block per scene, cut to fit its slot at about
  150 words per minute) ready for Google or Grok TTS;
- the raw takes.

You add the voice, then I re-time the cuts to the generated audio.

### Recording setup (your decisions: real workspace, real agents)

- **Your real workspace.** Before anything leaves this Mac, review every frame for:
  - tokens, keys and `.env` contents;
  - email addresses;
  - private repo names you don't want shown;
  - notification banners;
  - Claude/Codex account names.

  Blur in the edit, or retake. Mute notifications except Waylode's during takes.
- **Capture:** `screencapture -v -V<seconds> -k -R<x,y,w,h>` on the Waylode window only (not the whole
  display), with clicks shown. I drive the app through computer use. Take one 20-second pilot clip of
  scene 3 for your approval before shooting the rest.
- **One theme throughout** (Neural HUD or Midnight IDE), plus a light theme only in the customization scene.
- **You click** every trust prompt, "Admit anyway" and the scene-9 quit and relaunch.

**Agent tasks for the live scenes** (approved 2026-11-17). Each runs in a fresh worktree of Waylode,
and the diffs stay there for you to keep or drop:

| Agent | Task | Shows |
|---|---|---|
| Claude #1 | README: "6 formats" of coverage → 7 (adding SimpleCov) | Launch from a card; agent tree; worktree |
| Codex | `wiki/Security.md` and `wiki/Architecture.md`: Kingfisher is an optional second opinion, not the scanner | Second vendor; cross-vendor detection |
| Claude #2 | README: drop the "100K+ commits at 60/120 FPS" line | Edits README too, which triggers the collision warning against Claude #1 |
| Claude #1 (mid-run) | Files a follow-up card: "INSTALLATION.md: platform list and macOS-only testing" via `waylode_add_task` | Agents fill the board (scene 4b) |

The filed card stays on your real board, and MCP has no undelete.

**Narration files for TTS:** [`narration-short.txt`](narration-short.txt) and
[`narration-long.txt`](narration-long.txt), with timecoded blocks. The long file marks the sentences
that depend on in-flight features with `[IF LANDED]`.

### Short video script (75 s)

| Time | On screen | Narration (TTS) |
|---|---|---|
| 0:00–0:06 | Repo tabs, Agents tree filling with live sessions | "Many agents. Many repositories. One person." |
| 0:06–0:14 | Fast cut: scattered chat windows, then Waylode's one live view | "Most agent tools give you a chat window. Waylode gives you the whole workspace." |
| 0:14–0:26 | Task card → Launch Claude → worktree created → Codex launched on a second card | "Write a task, pick an agent, launch. Each one gets its own worktree." |
| 0:26–0:36 | Claude files a follow-up card; it appears in Backlog live | "When an agent finds more work, it files it on your board. Nothing gets lost." |
| 0:36–0:46 | Collision warning between the two Claude sessions; peer message | "Two agents on one file? Waylode warns you first, and they can message each other." |
| 0:46–0:54 | Manvi gate blocks a write into another checkout | "Claude Code and Codex commands pass a policy gate before they run." |
| 0:54–1:02 | Diff with blast radius → CI:local running affected tests | "DevMap shows what a change touches, and runs only the tests it affects." |
| 1:02–1:09 | Montage: branch stack tree, conflict editor, terminal splits, themes | "Plus a full git client and a terminal built for power users." |
| 1:09–1:15 | Logo, "Free · open source · runs on your Mac", URL | "Waylode. Free, open source, built for the agentic era." |

### Long video: script and shot flow

| # | Time | Scene | On screen | Voice-over (draft) | Depends on |
|---|---|---|---|---|---|
| 1 | 0:00–0:20 | Cold open | Pull back from one terminal to Waylode with 5 agents live across 3 repo tabs; the Agents tree fills | "This is what coding looks like now: five agents, three repositories, one person. Waylode is the place you run all of it." | Shipped |
| 2 | 0:20–0:45 | The problem | Quick montage: scattered chat transcripts and terminals, two agents editing one file, Activity Monitor in the red; then cut to Waylode's one live map | "Most agent tools give you a chat window per agent. But agents collide, wander outside their checkout and melt your laptop, and a transcript won't show you that. Waylode shows the work itself, to you and to your agents." | n/a (b-roll) |
| 3 | 0:45–1:30 | One workspace | Repo tabs → worktree stack switcher → Fleet `⌘⇧F` → Work → Overview with blocked worktree first | "Every repository, every worktree, every agent, in one window. Fleet compares them all. Overview puts what's blocked first." | Shipped |
| 4 | 1:30–2:30 | Task → agent | Tasks: quick add → Manvi refine → Launch: pick Claude, model and effort → new worktree created and seeded → second card launched with Codex | "Write the task, let Manvi tighten it, and launch. Each agent gets its own worktree, with build caches cloned and the code map already built." Measure the DevMap seed time at rehearsal; only quote a number you measured. | Shipped |
| 4b | (inside 4, +20 s) | Agents fill the board | Mid-run, the Claude agent notices an unrelated bug, calls `waylode_add_task`, and the card appears in Backlog live; a duplicate attempt is refused until related cards are reviewed | "When an agent finds something outside its task, it doesn't bury it in a transcript. It files it on the board, so nothing gets lost." | Shipped |
| 5 | 2:30–3:30 | Control plane | Agents tree with a parent and child; a session started outside Waylode appears; collision warning as both agents touch one file; agent A messages agent B via the peer inbox; Follow agent split | "Waylode sees your Claude Code, Codex and Antigravity sessions, even ones it didn't start. It warns before two of them collide, and lets them message each other instead of overwriting each other's work." | Shipped |
| 6 | 3:30–4:15 | Guards | A Claude session tries to write into another checkout → blocked by the Manvi gate; trust prompt; a commit made **in Waylode's composer** with a planted fake key → secret gate stops it; HEAD moves → undo snapshot restores | "Claude Code and Codex shell commands go through Manvi's gate before they run. Waylode checks its own commits and pushes for secrets, and the git operations it allows an agent to run can be undone." | Shipped; rehearse the exact blocked command |
| 7 | 4:15–5:00 | DevMap | Code → Map subsystems; History → Diff → blast radius; Work → Remote → CI:local runs only affected tests | "DevMap knows your code. See the blast radius of a change, and run just the tests it touches, for you and for your agents." | Shipped |
| 8 | 5:00–5:30 | Load scheduler | Kick off 4 agent builds → build slots queue them (queue place on each terminal pill) → Health shows slots and idle sessions → park an idle agent → host-load strip climbs | "Six parallel builds don't have to mean a frozen machine. The load scheduler gives heavy builds slots, queues the rest, and parks idle agents." | Shipped (governor refusal fires only under real memory pressure) |
| 9 | 5:30–6:15 | Terminal | Nested splits → split group → quit Waylode, reopen, sessions still running → browser pane on localhost → command blocks → copy last output | "A terminal for power users: splits, groups, and sessions that survive quitting the app." | Shipped |
| 10 | 6:15–7:00 | Git, fully | Graph with avatars → `git replay` branch stack tree and restack → AIMD batched Land Queue → ODB conflict proposal / 3-way conflict editor → PR review and merge → Actions rerun | "And it's a complete git client: graph, stacks, merge train, conflicts, pull requests and Actions, all in the same place." | Shipped |
| 11 | 7:00–7:20 | Insights montage | Pulse heatmap, Coverage gutter, 13-section Health verdict, Storage | "Pulse, coverage, health and storage, all computed on your machine." | Shipped |
| 12 | 7:20–7:40 | Make it yours | Theme gallery, switching through 3 themes, wallpaper, palette `⌘K` modes | "Twenty-one themes, your own wallpapers, a command palette for everything." | Shipped |
| 13 | 7:40–8:05 | Free + Labs + next | Comparison table card; Labs preview card; roadmap card | "Waylode is free and open source, and it runs on your machine." Then one Labs line, worded to match decision 2 in §11 (for example "In Labs: remote runners, device sync and a secrets vault"). | Slides |
| 14 | 8:05–8:15 | Call to action | Logo, URL, GitHub | "Download Waylode or try the live browser demo at waylode.vbcr.dev." | n/a |

---

## 7. Slide deck (16 slides)

1. **Title:** Waylode (also called "Whale" out loud), the command centre for agentic coding
2. **The shift:** from one dev/one branch to many agents, many worktrees, many repos
3. **Five problems:** lost map, collisions, damage, blind agents, melting laptop
4. **A workspace, not a chat window:** the two-column contrast from §1, then the layer diagram (Claude/Codex/Grok/agy → Waylode → git/GitHub/DevMap/Manvi), with "the same facts for people (UI) and agents (MCP)"
5. **One workspace:** tabs, stacks, Fleet (*Whale Pod*), Overview (screenshot)
6. **A board agents write to:** launch from a card; an agent filing a gap for later; verified Done (screenshot plus the five bullets from §3.5)
7. **Control plane:** agent tree, 3-layer CSR/ODB collision radar, cross-vendor A2A messaging (*Whale Song*) (screenshot)
8. **Guards:** Manvi 8-status gate, desktop-only trust, secret gate, CAS undo snapshots
9. **DevMap (*Whale Sonic*):** `StackedStore`, blast radius (`unattributed`-line honesty), affected tests, CI:local
10. **Load scheduler:** memory-pressure governor, build slots, idle session parking, host-load strip
11. **Terminal:** splits, split groups, persistent `waylode-ptyd`, localhost browser pane
12. **A full git client:** graph, `git replay` stack tree, AIMD Land Queue, ODB proposals, conflicts, PRs/Actions
13. **Insights and customization:** two-up (13 Health sections, 21 themes)
14. **Comparison:** the §2 table (`2026-11-27`), with the "where others are stronger" footnote (including Worktrunk)
15. **Labs preview and roadmap:** clearly labelled future
16. **Free, local-first, open source:** numbers (83 MCP tools = 72 `waylode_*` + 11 `devmap_*`, 4 prompts, 12 resource facets, 6 launchers, 330+ native commands), download link

Build it with the Slides artifact type or a `.pptx`, whichever you prefer (§11, decision 4).

---

## 8. Documentation refresh

**Fix these stale claims first.** Each one was found to be wrong against the code. The locations are
tracked files at HEAD (found with `git grep`). The gitignored `FEATURES.md` and `docs/PROMO.md` repeat
most of them.

| Claim | Where (tracked) | Correct version |
|---|---|---|
| "100K+ commits at 60/120 FPS" | `README.md:131`, `docs/FEATURES.md` (earlier line 385), `docs/ARCHITECTURE.md:475` | No frame-rate benchmark backs it. Quote `docs/PERFORMANCE.md:1367,1379` (100k-row lane solve ~41 ms, assembly ~58 ms) or drop it |
| "scaling to 1,000 repositories … 24 active watches" | `README.md:126` | 1,000 open tabs; 32 watched repos; 24 recents |
| "5-verdict ladder" | `README.md:232`, `docs/MODULE_INTEGRATION.md:52`, `docs/SECURITY.md:26`, `wiki/Architecture.md:40` | The code has 8 statuses; check `contracts/verdict.schema.json` before restating |
| Kingfisher as the secrets scanner | `wiki/Security.md:33`, `wiki/Architecture.md:77` | In-process scan; Kingfisher is an optional second opinion |
| "6 formats" of coverage | `README.md:151` | 7 parsed (+ coverage.py detected) |
| Search on `⌘⇧F` | gitignored `FEATURES.md` | That chord is Fleet; confirm the Search chord at rehearsal |
| Platform list | `docs/INSTALLATION.md` | Add Linux arm64 and Windows arm64 to match `release.yml`; state "tested on macOS; Windows and Linux builds available, not yet tested" |

**Files to update.** Edit the tracked ones. Root `FEATURES.md`, `docs/PROMO.md` and `docs/MANVI.md` are
gitignored, so changes there never ship.
- `README.md`: new hero line (§1), "Why Waylode" block, comparison link, new hero screenshot, refreshed 2.0 bullets
- `docs/FEATURES.md`: restructure to §3's areas, with status columns removed for released items
- New `docs/WHY_WAYLODE.md`: positioning plus the dated comparison table and sources
- New `docs/AGENTS_GUIDE.md`, or extend `wiki/MCP and Agents.md`: launching, guards, agent-to-agent messaging, collision workflow
- `docs/GETTING_STARTED.md`: a "run your first two agents" path
- `wiki/Home.md`, `wiki/Views.md`, `wiki/Keyboard Shortcuts.md`: new screenshots and current shortcuts
- `LABS.md` (private Labs repo): only after decision 1 in §11

---

## 8b. Website overhaul (waylode.vbcr.dev)

The page lives in the **Portfolio** repo (`~/Code/web/Portfolio`):
- `pages/GitPulse.jsx` (331 lines) and `pages/GitPulse.css`
- the catalog entry in `data/projectData.js` and route metadata in `lib/routes.js`
- screenshots under `public/assets/` in the Portfolio repo (PNG and WebP)

Updating Waylode does not publish the site.

**What's wrong today:**
- It pitches a git client ("A clearer view of your work") and has no agent story.
- It still lists retired sections (Resolve, Policy, Reflog as a section).
- Its screenshots are the September set.

**New page structure:**
1. **Hero:** the one-liner from §1, the hero-agents screenshot or a looping 15-second clip from the
   teaser, and Download plus GitHub buttons. Platform line: "For macOS. Windows and Linux builds are available but not yet tested."
2. **A workspace, not a chat window:** the two-column contrast.
3. **Five problems, five answers:** map, collisions, guards, code graph, load. Each has a short clip or a still.
4. **A board your agents write to:** the §3.5 story.
5. **Built for power users:** terminal, full git client, insights, themes.
6. **Comparison:** the dated table with its sources, linking to `docs/WHY_WAYLODE.md`.
7. **Numbers:** only rows from the metrics table in §3.
8. **Free vs Labs:** "Everything local or on your own machines is free." Then the Labs preview: free
   Labs (runners, vault) and paid Labs (sync, team, Jira/Trello and other issue-tracker integrations),
   marked "coming". No prices until decided.
9. **Docs hub:** refresh the existing guide cards (getting started, tasks, terminal, MCP and agents,
   plus the new agents guide).
10. **Footer:** MIT, the privacy statement (use the wording only after the telemetry audit in §3.13), changelog.

**Process:** work in the Portfolio repo, in a session rooted there. Regenerate WebP from the new PNGs
and check the page at phone width. Publish after the Waylode docs PR lands, so the links resolve.

---

## 9. Screenshot shot list (replaces `docs/assets/*`, last updated 2026-09-15)

Take these from the real app on your real workspace, with the same frame review as the videos. Use harness pages, served by the `gitpulse-harness`
launch config (`vite.harness.config.ts`, port 5188), only for states you can't stage. Never caption a
harness capture as live data.

| File | Shot |
|---|---|
| `hero-agents.png` | 3 repo tabs, Agents tree with 5 sessions, terminal dock with a split |
| `overview.png` | Work → Overview: blocked worktree first, stack hierarchy, branch status strip |
| `tasks-board.png` | 5-column board with a card mid-launch |
| `task-launch.png` | Launch sheet: agent, model, effort, worktree |
| `agents-tree.png` | Nested parent/child sessions with attention filter |
| `collision.png` | Collision radar or guard notice between two agents |
| `agent-inbox.png` | Peer messages between two agents |
| `guard-blocked.png` | Manvi gate refusing an out-of-checkout write |
| `devmap-map.png` | Code → Map subsystems (replaces `DevMap.png`) |
| `blast-radius.png` | Diff with the blast radius panel |
| `graph.png` | Graph with avatars and hover card (replaces `screenshot-graph.png`) |
| `branch-stack.png` | Stack tree mid-restack |
| `conflicts.png` | 3-way conflict editor |
| `remote.png` | PR detail with checks and Actions rail |
| `terminal-splits.png` | 4-pane nested split, command blocks |
| `host-load.png` | Host-load strip and popover (after it lands) |
| `insights.png` | Pulse heatmap; also refresh coverage/health/storage |
| `themes.png` | Theme gallery, 2 themes side by side |
| `social-banner.jpg` | Rebuild from `hero-agents.png` |

---

## 10. Recording gate and production checklist

You said: commit and merge everything, then launch a live preview and record. The gate is concrete:

1. **Baseline landed (`HEAD` `33c6e0862`, checked `2026-11-27`).**
   The features that were in flight on `2026-11-17` — terminal split groups and copy actions,
   host-load strip, repo logos, launcher icons, explorer sidebar, `dcgrep` search, wallpaper motion,
   and opt-in agent shell reads — have landed on `main` alongside Mavi threads, AIMD batched Land Queue,
   pure-ODB Conflict Proposals, `git replay` stack restacking, and `StackedStore` DevMap overlays.
   (Note: 20 experimental MCP wrappers and 18 dirty-WT IPC handlers remain in-flight outside `HEAD` and stay excluded from launch claims.)
3. **Go green:** `bun run ci:local` and `bun run check`. Then `bun run mcp:install` and
   `bun run mcp:doctor` (all OK), and `bun run check:schema-parity`. Build the app with
   `bun run tauri build` and install it, then relaunch Waylode into it. Record from the installed
   build, not `tauri dev`, and write that build's commit into each video's notes. The app running on
   2026-11-17 dated from Nov 15, older than the binary on disk, so relaunching matters.
4. **Push `main`.** It is 210 commits ahead of `origin/main`, and the README images load from GitHub's `main`.
5. **Rehearse every scene** on the installed build and your real workspace. Confirm each shortcut and
   demo path in §3, the exact command the gate blocks in scene 6, and that a session survives quit
   in scene 9. Fix anything that fails before recording.
6. **Record:** a 20-second pilot of scene 3 first, for your approval. Then each scene as its own take,
   so any one can be re-shot. Edit the silent cuts with captions. You generate the TTS from the
   narration files, and I re-time the cuts to the audio.
7. **Publish order:** Waylode docs and screenshots PR → website (Portfolio repo) → deck → video → posts.

---

## 11. Open decisions for you

1. **Labs tiers.** Decided: you charge only where Waylode carries infrastructure cost (relay sync and
   team, hosted runners, and a few non-local integrations). Local, user-owned and sign-in are free (§5).
   Still open: the Pro and Team prices.
2. **Labs in this launch?** Recommendation: preview only. No release build enables `cloud-labs`, and
   sync, the vault and the kill switch need external crypto review first.
3. **Competitors.** Ten are researched: Claude Code, T3 Code, VS Code, Cursor, Conductor, Codex,
   Zed, Warp, GitKraken and Tower. Recommendation: put all ten in `WHY_WAYLODE.md` and on the site.
   The slide shows the six closest (Claude Code, T3 Code, Cursor, Zed, Warp, GitKraken), dated and
   sourced, with the "where others are stronger" row. The video shows one table card.
4. **Deck format and voice:** a Slides artifact vs `.pptx`; your own voice vs captions only.
5. **Website.** Decided: in scope, as a full overhaul (§8b).
6. **What to record from.** You asked for a live preview. Recommendation: rehearse in the live
   preview (`bun run tauri dev`), but record from the installed release build. The dev build differs
   in startup, icons and signing prompts, and you only want to record once.
