# Running agents in Waylode

[Documentation index](README.md) · [Getting started](GETTING_STARTED.md) · [Why Waylode](WHY_WAYLODE.md) · [Tasks and workspaces](TASKS_AND_WORKSPACES.md) · [MCP and Agents (wiki)](../wiki/MCP%20and%20Agents.md)

Waylode (also called "Whale") launches coding agents, watches them, guards them and lands their work. It does not replace
the agents: Claude Code, Codex, Antigravity, Grok and Manvi still run as their own CLIs, under their own
permissions. This guide covers the parts that Waylode adds around them. The tool-by-tool MCP reference
is the wiki page [MCP and Agents](../wiki/MCP%20and%20Agents.md).

Contents: [Connect an agent](#connect-an-agent) · [Launch from the task board](#launch-from-the-task-board) ·
[Guards and trust](#guards-and-trust) · [Isolation and Keep Awake](#isolation-and-keep-awake) · [Agent-to-agent messaging](#agent-to-agent-messaging) ·
[The collision workflow](#the-collision-workflow) · [Agents file follow-up tasks](#agents-file-follow-up-tasks) ·
[Limits](#limits-to-know)

## Connect an agent

Open **Settings → Agents → Connect your agent**. It shows a plan first and changes nothing until you apply
it. On apply it links the app's bundled `waylode-mcp` and `waylode-hook` into `~/.local/bin` and registers
the `waylode` MCP server with Claude Code and Codex through their own `mcp add` commands (plus legacy `gitpulse-mcp`/`gitpulse-hook` compat links where needed). Antigravity is not in that list: it gets the plugin synced automatically, on Unix, when session alerts and their configure-agents option are both on. Cursor is not registered by this card (the Cursor plugin is a manifest plus, on `main`, a hooks file that delivers peer messages). If the Waylode
Claude Code plugin is installed, it already provides the server and the hooks, so use the plugin or the
direct registration, not both. The first beta (`v0.2.0-beta.1`) installed as `GitPulse.app` with `gitpulse-*` binaries and `gitpulse_*` tools; beta.2 uses the Waylode names.

The MCP server gives an agent the same facts the UI shows you: `waylode_insights` for worktrees, live
sessions, collisions, ledger and code-graph health, plus `waylode_sessions`, `waylode_collision_risk`,
`waylode_change_context`, the task-board tools, the `devmap_*` code-graph tools (*Whale Sonic*) and the worktree
coordination tools (legacy `gitpulse_*` tool aliases also resolve, and `WAYLODE_MCP_EXPOSE_LEGACY=1` advertises them). The server exposes 119 tools (106 `waylode_*` + 13 `devmap_*`, including PR and merge-queue tools such as `waylode_pr_list`, `waylode_pr_triage`, `waylode_pr_order`, `waylode_pr_merge`, `waylode_merge_queue_plan`, and `waylode_worktree_merge_batch`, plus `waylode_launch_preflight`, `waylode_plan_wave_batch`, `waylode_host_load`, and `waylode_checkpoint_restore`), 4 prompts (`waylode_preflight`, `waylode_collision_triage`, `waylode_handoff`, `waylode_session_brief`) and 17 resources (15 facets, a manifest and a health document). Five facets are for coordinating with other agents: `waylode://peers{+repo_path}`, `threads`, `handoffs`, `radar` and `blast`. Five of the tools, `waylode_thread_*`, are listed only once delegation by agents is turned on, which is off by default. The Git-backed read tools work in any MCP client for repositories a person has approved, that sit inside a trusted folder, or that are *inert* (their own Git setup names no program to run; the task board, reads included, and the agent-to-agent reads still need an approval, see [Security](SECURITY.md); beta.1 answers only repositories you trusted in the desktop app); the MCP server never grants trust. The MCP binary ships inside the app, with no separate download. The plugin also ships 12 skills (a2a, collisions, commit-and-merge, insights, load, merge-prs, merge-train, parallel-tasks, tasks, terminal, worktrees, wrap-up) for Claude Code and Codex; Antigravity's plugin carries MCP, skills and hooks, but registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes). The hooks are what enforce the guards, so a
missing `waylode-hook` leaves them off while sessions look normal. Which agents run the `PreToolUse` guards is under **The Manvi command gate** below. For Claude Code, the plugin also registers `WorktreeCreate` and `WorktreeRemove` hooks (beta.1 and `main`; Claude Code only), which give `claude --worktree` worktrees copy-on-write caches, `.worktreeinclude` and a seeded DevMap store, and a load-gate hook that refuses heavy cargo, go and test commands in any Claude Code session whenever the governor would refuse a launch (even in bypass mode). `bun run mcp:doctor` (source checkouts)
and the Settings card both report that.

## Launch from the task board

The board is where you start agents. In **Work → Tasks**, or the global **Tasks** board, choose
**Send to agent** on a card. The form asks for:

- **Agent**: Claude, Codex, Grok or Antigravity, and how it runs: **Terminal** (a task-bound session in the
  dock) or **Managed** (Manvi supervises the run and shows its requests in Waylode; the form says which
  agents support it). Shell sessions are for your own use.
- **Working checkout**: an open repository tab, or the folder beside that repository's git directory.
- **Permission mode**: remembered for next time, except `Bypass permissions`, which you must choose again,
  with its acknowledgement, for every attempt.
- **Model, effort and advisor for this launch** (terminal handoffs): Claude Code takes model, effort and
  advisor; Antigravity takes model and effort; Codex and Grok take model. A blank field keeps the default from **Settings → Agents**. The
  values are recorded on the attempt and are not remembered for the next launch. A Manvi managed attempt
  takes none of these, because Manvi sets its model.
- **Run in a new worktree** (opt-in): Waylode creates `.gitpulse/worktrees/<task>-<id>` on a new
  `gitpulse/<task>-<id>` branch, hidden from `git status` through `.git/info/exclude`. When the selected
  checkout already holds an agent, the form says which task holds it and selects a new worktree for you.

Each launch is one tracked attempt, in the selected checkout, or in a new worktree when you choose one or that checkout is busy. A terminal attempt opens a task-bound session in the terminal dock;
finishing the process does not accept the task. When the agent stops, the attempt's row offers review, merge (pinned to the commit that was verified) or discard. If a repository turns on the review gate, an attempt's commits cannot be merged or cherry-picked until a person records a review there. The agent's brief names the task on its `Task:` line, so
the agent can read it back with `waylode_get_task`.

**Done means verified.** When the agent calls `waylode_complete_task` with `done`, the card moves to Done
only if Manvi's verification passed for the head the agent's worktree is still on. Otherwise the card
moves to Review with the reason (`held_for_review`), and no argument changes that. An agent never reopens
a card that is already Done. With no model chosen in Manvi, Waylode asks before it sends the first task to be checked (**Settings → Agents → Verify finished tasks automatically**).

You can run several attempts at once. The limit is **Settings → Agents → Agents running at once**, from 1
to 64 (8 until you change it); terminal sessions are capped separately, 32 across repositories by default.
When a launch is refused or a worktree is not needed after all, Waylode removes the worktree and branch it
created for the attempt. An attempt holds its checkout until its process is known to have ended.

You can also start sessions directly from the dock, without a task: the launchers are Shell, Claude,
Manvi, Codex, Grok and Antigravity, plus a Browser tab for local dev servers (macOS). A plain dock launch runs in the current checkout; the dock's "Isolated Worktree Agent Split…" gives the agent its own worktree.

![The Agents view: every agent session with its checkout, presence and what needs your attention](assets/agents-tree.webp)

## Guards and trust

**Per-repository trust.** Opening a checkout asks for **Trust and Open**. Trust is per repository (bound to
its common Git directory), is stored outside the repository, and can be revoked from the tab. On macOS the
desktop grants it. On a headless Linux host (built from source; no Linux build is published), where there is
no desktop, the person who owns the host grants it in a terminal with `waylode-mcp trust <path>`: it shows the
repository and asks them to type its folder name; `--yes` skips the question for a setup script and is
recorded as scripted; `--list` shows who recorded each grant; `--revoke <path>` removes one, and the
repository is then always asked about. That command exists only in the headless build (the desktop app's copy
says so and exits 1). Its grant forms (`<path>` and `--folder`, `--yes` included) refuse inside an agent
session; `--list` and `--revoke` do not (they grant nothing). It is a speed bump rather than a gate on a host where
the agent runs as the same user: the label records how a grant was made, not who made it.
A repository whose own Git files name no program to run (no hooks but samples, no `include`, no
program-naming key, no submodule) is *inert*: Git and the repository read tools work in it with no approval,
on Unix. The task board, reads included (`untrusted_repository`), the agent-to-agent reads, every write,
agents, terminals, script runs and installs still ask.
`waylode-mcp trust --folder <dir>` (or Settings → Agents → Trusted folders) trusts every repository inside a
folder, including ones added later; `--list` shows folders and `--revoke --folder <dir>` removes one. A folder
another account owns or can write is refused, and the prompt offers `Trust <parent folder>` when the folder
above a repository may be trusted.
The MCP server refuses an untrusted repository that is not inert (`untrusted_repository` for the task
tools, `REPOSITORY_TRUST_REQUIRED` for the others), refuses every tool that is not read-only in an inert one,
and never grants trust itself. Trust permits the repository's hooks and project tools to run under your
account. It is an execution decision, not an OS sandbox.

![The Trust this repository? prompt, shown when a new checkout is opened](assets/trust-prompt.webp)

**The Manvi command gate (Claude Code, and Cursor when you turn it on).** For a Claude Code session with the plugin's hooks registered, each shell command passes
`waylode-hook command-gate` before it runs, and each file write passes `collision-guard`. Of the others, Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes), the Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did; Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin; Grok gets none. In `bypassPermissions` mode the gate and the collision ask report what they would have refused instead of enforcing it (the host-load refusal, `enforce`-mode claims and your own command deny rules still deny). Those rules (**Settings → Agents → Command deny rules**, on `main`, empty at first) are matched on a command's text before Manvi is asked; they help against mistakes and are not a security boundary. The gate is
Manvi's policy engine. It returns one of three actions (`allow`, `warn`, `deny`), and Waylode renders every
decision as one of eight statuses, defined in [`contracts/verdict.schema.json`](../contracts/verdict.schema.json):

| Status | Meaning |
| --- | --- |
| Allowed | The rules passed with nothing overriding them (`clean` in the contract) |
| Warned | Proceeds with an advisory recorded |
| Demoted | A posture or gate mode downgraded a denial to an allow |
| Granted | An override cleared a soft block |
| Widened | The write was allowed by scope the executor appended to its own task |
| Degraded | A check could not run, so the decision is not the one a full check would reach |
| Blocked | Refused (`denied` in the contract); the reason names the rule |
| Unchecked | No decision exists, for example the harness is missing. Never rendered as allowed |

Each rule has a severity. Hard rules (for example force push, a protected reset, a path outside the root,
a secret path, or command substitution and heredocs inside a gated command) cannot be cleared by any grant.
Soft rules (task-scope and lease rules) can be demoted by posture or cleared by a grant. When a session is bound to a task scope, writes into
another checkout of the same repository are refused too. Hooks never answer `allow` on their own, so they
cannot override your own permission rules, and a hook failure never blocks a tool call, except that
a long command is refused while Manvi's answer is missing.

**Other guards.** The secret gate (`dc-redact`) scans commits and pushes that Waylode makes and branches it lands without a checkout; it does not
catch an agent's own raw `git commit`, unless you put the same scan in the repository's Git hooks (`waylode-hook install-pre-push --secret-scan`, [Security](SECURITY.md#secret-scan-as-git-hooks)). Claude Code's gated git commands record pre-operation snapshots under
`refs/gitpulse/ops/` (macOS only, best effort: a command is logged as unsnapshotted if the snapshot deadline is missed; Waylode's own UI git operations snapshot too), which you can restore with a checked undo from HEAD moves. Agents can list them over MCP but not undo one. Opt-in turn checkpoints
under `refs/gitpulse/turns/` capture the working tree (off by default — toggle **Settings → Agents → Agent safety and checkpoints** or click **Enable turn checkpoints** in the Turn checkpoints panel; on Linux and Windows, where the agent's hook writes them itself and skips a repository it can't snapshot in 3 seconds, on `main` only): Claude Code at a turn's start and end,
Antigravity at a turn's end only, and local Manvi threads at both once you also turn on **Also capture Manvi threads** (on `main`). Capture and the `waylode_turn_checkpoints` MCP tool are in beta.1 and `main`; on `main`, the in-app Turn checkpoints panel lists turns, diffs them, and provides a guarded **Restore** button (with dirty-tree confirmation and a pre-restore `refs/gitpulse/ops/` undo snapshot), alongside the `waylode_checkpoint_restore` MCP tool. Shared-checkout and cross-worktree claim guards (`shared_checkout_guard` and `cross_worktree_claim_guard`, defaulting to `ask`) are also configurable under **Settings → Agents → Agent safety and checkpoints**. Signal Guard (Claude Code only) refuses an agent's `pkill` or `killall` pattern kill that would reach Waylode or an agent session.

![A commit from Waylode's composer blocked by the secret scan: nothing was committed, and the finding names the file and line](assets/guard-secret-blocked.webp)

## Isolation and Keep Awake

**Settings → Agents → Runtime isolation level** (on `main`, not in beta.1) is off the command gate. Native is the gates above, and is not an OS sandbox. Contained uses the provider's own sandbox where it has one, and wraps Grok and a raw shell in `sandbox-exec` (macOS) or `bwrap` (Linux), failing closed when that program is missing. A Contained session can still read the repository's `.env` files, and Claude, Codex and Antigravity inherit your tokens; two switches there, both off, change that. Container runs the lane in an ephemeral OCI container or Apple microVM against a one-commit shallow clone. A managed Manvi run refuses to start while Contained or Container is selected. A Manvi chat thread on this computer follows the level: it uses the provider's own sandbox or Waylode's, or is refused. The limits, including what an allowlist does not actually block, are in [Security](SECURITY.md#terminal--process-isolation).

**Keep Awake** (macOS, Settings → Keep Awake) holds the machine awake for a chosen time, and can start while agents are running. Lid-closed sleep prevention needs a sudoers rule the person installs; the app never asks for an admin password. `waylode_awake_status` and `waylode_awake_session` do nothing until `"mcp": {"awake": true}` is set in `tools.json`. That switch starts off.

## Agent-to-agent messaging

Agents on different worktrees can talk to each other instead of overwriting each other's work. This is the
A2A peer bus (*Whale Song*) for Claude Code, Antigravity, Codex, Cursor and Manvi-managed runs; structured asks
(`waylode_inbox_*`) work for any MCP client. The peer inbox tools are:

| Tool | Use |
| --- | --- |
| `waylode_agent_register` | Register a live session (Claude Code, Antigravity, Codex or Cursor; a Manvi-managed run registers with surface `managed`) with a role and a wake mode (`boundary` or `auto`), plus an optional `model`, `skills` and `status_note` (deregister on wrap-up with `waylode_agent_deregister`, or tear down idle/kickoff sessions with `waylode_session_teardown`). Several sessions may hold one role and send as it, but claims made under it stay with the session that made them, so claim files under your own `peer_id`. After `/clear`, a Claude Code agent registers again with its new session id, under the same `peer_id`, which keeps its claims, or another; after `--resume` it keeps its record. Neither works for a session or a record that is another running agent's, of whatever provider (`peer_takeover_refused`, `session_in_use`), nor while the running sessions cannot be read (`session_unverified`: try again). Until a cleared agent has registered again, a kickoff to a name that holds claims is refused (`claims_held`), and the refusal names the peer the agent is now and how to free the name. That is so only when Claude Code's `SessionEnd` hook gave `clear` or `resume` as the reason; after any other end the claims are free. Leave `pid` out for yourself. A peer without a session id is not protected: any agent can deregister it |
| `waylode_agent_peers` | List live and resumable peers across the repository's worktrees. The default list leaves out exited peers, `dormant` Antigravity IDE conversations (idle for over 2 hours, no presence lock of their own) and resumable sessions idle for over 24 hours; `include_exited: true` lists them, and the `discovery` object counts what was hidden (`exited_hidden`, `dormant_hidden`, `stale_resumable_hidden`). `ok` is false when `git worktree list` failed (`worktrees_ok`, `worktrees_source`, `error`); a peer whose kind the live scan could not observe (`scan_ok: false`, `scan_error`) is `unknown`, never `exited`, unless a saved transcript keeps it `resumable` |
| `waylode_agent_send` | Send a message to one peer, several (`to_peers`), all live peers (`to_peer: "all"`) or a provider class (`provider:<name>`, at most 32), up to 16 KiB on the bus (a session mailbox keeps up to 6 KiB inline, then a preview and a pointer to the bus copy); handoffs go to exactly one peer; `in_reply_to` answers an earlier message. An ambiguous target is refused rather than guessed; a selector matching both a live and a dormant peer picks the live one (live, then dormant, then resumable). `to_peer: "provider:<name>"` (a prefix only) fans out to every live peer of that provider. `include_change_brief: true` has the server read your checkout and send what it finds beside the text (see below) |
| `waylode_agent_handoff` | Hand work to a peer as a typed envelope with your HEAD as `base_oid`; `include_uncommitted` shares your tracked changes plus the named `files` as a commit under `refs/waylode/handoffs/<handoff_id>`. Secret-like names are always refused, and ignored files are refused unless `force_ignored` is true (which never overrides a secret-like name). `base_on_remote` is false when no remote branch held your HEAD at the last fetch: push it before anyone in another clone starts from it. An offer takes `include_change_brief` too |
| `waylode_agent_result` | Report a handoff's outcome. `from_peer` is self-asserted, so this guards against mistakes, not impersonation; a handoff with limits also needs the caller's own process to prove who it is. Only the addressee may report any status and, once a session has accepted the handoff, only that session (`handoff_accepted_by_another` otherwise). When that session has ended, another session of the addressee may, unless the handoff carries limits. The delegator may only report `cancelled`, while the handoff is open. `done` needs a `head_oid` that descends from the stored base with `commits_ahead` > 0, or evidence when the handoff shared no snapshot or is read-only. A verified `done` or a `cancelled` result deletes the snapshot ref; an offer that only ran out of its 24 hours keeps the ref for 14 days after it was closed and still takes a result; refs unanswered for 14 days are swept when a new handoff is created |
| `waylode_agent_inbox` | Read unread messages, deduplicated. A read only peeks; pass `ack: true` to acknowledge what it returns. A `for_peer` that matches several peers is refused with their `peer_id`s; a failed acknowledgement is reported in `ack_error` and `acked_count` counts only what succeeded |
| `waylode_agent_wait` | Block for up to 45 seconds for a reply, with at most 8 waiters at a time per server process. It acknowledges what it returns (`ack` defaults to true); pass `ack: false` with `since_seq` and `since_mailbox_ms` to wait without consuming (see below). Like the inbox, it returns `has_more` and `dropped_before_seq`. It resolves the peer once, then polls only the bus file and the mailbox, so a peer that registers after the wait starts is not picked up until the next call. When the agents it waits for are waiting for it, the one that began to wait last returns early with `deadlock`: the cycle, and what to do |
| `waylode_wait_graph` | Show who waits for whom: running waits, open asks and open handoffs. `deadlocks` are cycles in which everyone is waiting now and nobody outside can help; `potential` ones can still end by themselves. Only waits that name somebody, by a caller whose process proves who it is, are recorded, so an empty list is not proof that nobody is stuck; `gaps` says what could not be placed |
| `waylode_statements` | List what agents stated in handoffs and results, and who checked it. Everything starts `unverified`, whatever its text says, and reads as `tainted` when something it rests on was refuted. `verified` is a reviewer's word; Waylode does not check facts |
| `waylode_statement_review` | Mark another session's statement `verified` or `refuted`, with evidence, or take a verdict back. The reviewer's own process has to prove its session, and the author cannot review itself. The agents that hold a refuted statement, or something built on it, get a note |

Live delivery, where messages reach the session without polling (at session start, after tool calls, on prompt submit and on Stop,
through the `peer-inbox` hook), covers Claude Code and Antigravity sessions Waylode launched; at this
release the delivery hook leaves sessions it did not launch alone. Manvi managed runs get messages
through Manvi. On `main`, Codex and Cursor sessions get them at hook boundaries (`peer-inbox` from their plugins' hooks files) and can poll with `waylode_agent_inbox` or `waylode_agent_wait`. Separately, the `waylode_worktree_*` family carries lane-level handoff messages
(`waylode_worktree_send_message`, `waylode_worktree_inbox`), for example an interface-change notice to
every sibling lane. You can send an agent a message yourself with **Send to agent** on a live Claude Code or Antigravity session or a Manvi managed run;
Waylode shows a preview and waits for your confirmation before delivering it.

What you write on a thread, in the agent inbox or on a task's page, ends the asks open there as follows:

| Open ask | A reply | The answer form of a structured ask | Resolve with a note |
| --- | --- | --- | --- |
| An agent's, to you, to nobody in particular or to a group such as `all` | ends | ends | ends |
| An agent's, to another agent | stays open | ends | ends |
| Your own | stays open | has none | ends |

It goes to each agent whose ask it ends, to the agent you had put your own ended ask to, and to the agent it is
addressed to. A reply and a resolving note are addressed to the agent that started the thread. If all that names nobody,
as on a thread you started where no agent waits, it goes to the last agent that wrote there or that you wrote to. Your
own ask also ends when it is answered or withdrawn. If an agent cannot be reached, the app says which one.

The `waylode_agent_send` result has a `mailbox` object saying whether the recipient's mailbox took the message (`deposited`, with a `reason` of `full`, `refused`, `no_session`, `unavailable`, `no_live_peers`, `no_recipient`, `unresolved_target`, `other_host`, `outbox_full`, `failed`, `hop_limit` or `already_delivered` when it did not). `no_recipient` and `unresolved_target` mean the message named nobody, or nobody who can be reached; `other_host` that it waits for a packet to another clone, and `outbox_full` that too many already do. A peer may hold at most 7 pending messages per session; the last slot carries one notice per repository pointing the recipient at `waylode_agent_inbox`. Other `delivery_outcome` values are honest about the wake: `woken_immediately` (a waiting listener or a managed run answered), `queued_for_next_turn` (a managed run mid-turn, or a dormant IDE conversation that reads it on its next human turn), `queued_for_hook_boundary` (the plain default), `wake_scheduled` and `awaiting_banner_confirm` (an Antigravity tab hosted in Waylode), `queued_for_main_wake`, `requires_resume` (the recipient's session is over, `resumable` or `exited`, so no hook shows it the message: it is read when that session is resumed, or by an agent that reads the inbox under that name), and the summaries `broadcast_delivered`, `fanout_delivered`, `partial_delivery` and `delivery_failed`. A kickoff with `spawn` reports `started: false` for `spawn_requested`, `queued_for_main_wake`, `launch_scheduled` and `owner_offline_queued`, because nothing is running yet, and for `no_desktop_on_host` (a headless host, where no desktop will ever spawn it and nothing was queued, so it will never start later: start the agent yourself). A `delivery_outcome` of `bus_only` means the message is on the bus but not in the mailbox, so only an inbox or wait call will show it. A message exactly at its hop limit is still deposited, with `delivery_outcome` `paused_hop_limit` and `auto_wake_suppressed: true`: it never auto-wakes a waiting session, and the bus row is the record, and the recipient or a person can read it with `waylode_agent_inbox`. A reply past the limit is on the bus only (`mailbox.reason` `hop_limit`, not deposited), so a mid-turn peer is not shown it. A message nobody read within 2 hours is removed from the recipient's mailbox and the sender gets a `delivery_expired` notice at its next hook boundary; it never wakes the sender's `Stop`. Envelopes paused at the limit by an earlier version may still sit in a mailbox; a session waiting there (a `Stop` wait, for example) looks past such a refused message to the first deliverable one and keeps waiting while only refused ones are pending.

On `main` (not in beta.1), to page or to wait without consuming, pass `ack: false` and resume from the previous result: `next_since_seq` goes in `since_seq` (it is the last bus seq returned when the page was cut, else `latest_seq`, so a cut page loses no row) and `mailbox_cursor_ms` goes in `since_mailbox_ms`. Envelopes the bus does not hold (a person's message, or a peer or steward message whose bus row was evicted) have no bus seq to page by, so they page by `since_mailbox_ms`, the creation time in milliseconds; each mailbox stamps its envelopes strictly increasing in publish order (on Unix, where the stamp is assigned under the session's file lock), so "newer than the cursor" is exact. Passing `since_mailbox_ms` also makes an evicted steward envelope page by it instead of `since_seq`.

**Names, roles and jobs.** Every agent has a short unique `callsign`, such as `amber-otter`, given by Waylode or chosen with `waylode_agent_register`. Address it as `amber-otter` or `@amber-otter`. A `role` says what an agent does and a `job_id` which job it is on; several agents may share either. `to_peer: "role:<name>"` and `"job:<id>"` reach every live agent that has it except the sender, at most 32, and are refused rather than sent to nobody. An exact id always wins over a callsign, and a callsign over a role. All three are what the agent says about itself: they help to choose whom to ask and are proof of nothing.

**Say what changed, not only that it did.** With `include_change_brief: true`, the server reads the checkout the sender is registered in and stores a `change_brief` on the message: the head commit and branch, the uncommitted files, what DevMap says they reach and how current its index was, the files other checkouts also changed with the branches of those checkouts, and `base_on_remote`. Each part says whether it was read: a missing index is `impact.ok: false` with the reason, never "no impact". Names that look like credentials are left out and counted in `withheld`, and lists are cut to fit (`truncated`), because body and brief share the 16 KiB. Inbox, peek and wait show it, a hook names it in one line, and `waylode_agent_status` with the `msg_id` shows it after the message was read. Its `trust` is `computed_in_this_clone`, or `unverified_claim` when it came from another host.

**Agents of another clone.** The bus ends at one clone. To reach an agent on another machine, a person carries packets with `wl a2a`, over `ssh` or in a file; Waylode opens no connection for it.

`wl` comes with the app, but only the Linux `.deb` and `.rpm` put it on your `PATH`. Where it is not, write its full path instead of `wl`:

| Install | Where `wl` is |
| --- | --- |
| macOS app | `/Applications/Waylode.app/Contents/MacOS/wl` |
| Windows | `wl.exe` in the install folder: normally `%LOCALAPPDATA%\Waylode` for one user, `C:\Program Files\Waylode` for all users |
| Linux `.deb` or `.rpm` | `/usr/bin/wl` |
| Linux AppImage | Inside the image, so not reachable: use the `waylode-cli` archive |
| `waylode-cli` archive of a stable or beta release | The folder you unpacked it in |

The same holds on the other host, and a command that `ssh` runs often has a shorter `PATH` than your terminal there. So give the full path inside the quotes, as in `ssh laptop '/Applications/Waylode.app/Contents/MacOS/wl a2a host --label laptop --repo ~/app'`. The lines below write `wl` for short:

```sh
wl a2a host --label desk                                        # once in each clone
ssh laptop 'wl a2a host --label laptop --repo ~/app'
wl a2a export --to laptop | ssh laptop 'wl a2a import --repo ~/app'
ssh laptop 'wl a2a export --repo ~/app --to desk' | wl a2a import
```

To carry a file instead, write it with `--out <file>` and read it with `--in <file>`. Do the same in Windows PowerShell before 7.4, which re-encodes what goes through `|` and `>`.

After the first packet, `waylode_agent_peers` lists the other clone's agents in `remote_peers`, apart from `peers`: never live, only `remote` or, once the packet is over 30 minutes old, `remote_stale`. Send to `<callsign>@<host>` or to the `peer_id` listed there. The answer is `queued_for_export`, not delivered. `waylode_agent_status` then says `exported`, `received_by_host` and `read_by_remote` as packets come back, or `refused_by_host` with a reason. A message that got no answer goes into every later packet for 30 days, and one that arrives twice is delivered once. When two hosts have one label, this one included, an address with it is refused as `ambiguous_host`; use the host id instead. An imported message comes from `remote:<host id>:<peer id>`, has the kind `remote_<kind>` (a `note` stays `note`) and reads as `untrusted_teammate_agent`, with its host in `remote`; answer it with that id as `to_peer` and its `msg_id` as `in_reply_to`. It never wakes an idle agent and never answers or closes an ask here. A change brief crosses with its message, as that host's claim. A structured ask to an agent there crosses as a message, `remote_ask`; its open or answered state stays here, and an answer that comes back is a message that does not close it, so withdraw the ask when you have it. Withdrawing takes the message back only while no packet holds it: an exported copy still arrives, and the asking agent's withdrawal follows in the next packet. What a person writes in the agent inbox, a reply, a new ask or a withdrawal, stays in this clone, so the agent there is not told, although the thread here may show as answered: ask an agent here to send it. A `msg_id` stands for one message to one agent, so sending it to another agent of that host is refused (`msg_id_used`), as is one that looks like a credential (`msg_id_credential`), and repeating it after 30 days without an answer says `export_unanswered`. Everything else stays in one clone: handoffs and kickoffs, lane and file claims, the code graph, and commits, which only `git push` and `git fetch` move. So push the branch and send a message. A host's agents are reached one by one, never through `all`, `role:` or `job:`. `wl a2a import` exits 0 when all of a packet was taken, 1 when it was refused whole, 2 for a usage error or an untrusted repository, and 3 when part of it was not taken.

Every read of stored messages (`waylode_agent_inbox`, `waylode_agent_peek`, `waylode_agent_wait`, `waylode_inbox_read`, `waylode_worktree_inbox` and `waylode://threads`) gives each one a `trust`: `person`, `host_governor`, `unverified_peer_agent` or `untrusted_teammate_agent`. Only `person` is an instruction from you: a message you sent that Waylode could verify, or your own row on the bus. One it could not verify, and Waylode's notice that a mailbox is full, read as `unverified_peer_agent`.

To answer a message, pass its `msg_id` as `in_reply_to`. The message must still be on the bus, or the send is refused. A delivered message's header tells the reader to reply with `in_reply_to` set to its `msg_id`, so the reply carries the hop count even without a thread. An exact retry (same `msg_id`, same payload) reports the stored message's hop and mailbox outcome rather than recomputing them, and does not wake or deposit for the recipient again once an earlier delivery of that row succeeded (`mailbox.reason` `already_delivered`; the guarantee holds within one MCP server process, which remembers the delivery, or once the recipient has read the row, which the bus records): `replayed: true` means `delivery_outcome` is the stored outcome of that earlier delivery, and a `delivery_outcome` of `already_delivered` means the recipient had already read the row. A retry after a failed or timed-out delivery still delivers. An `in_reply_to` naming a row the bus no longer holds is refused, also when the row is evicted while the send is in flight. The reply joins the answered message's thread when you name none. The server, not the caller, derives the hop of a `waylode_agent_send` message, under the bus lock so a concurrent send cannot read a stale thread: it is the highest of an explicit `hop`, the `in_reply_to` message's hop plus one, the thread's last hop plus one, and 1. A chain of replies therefore reaches the hop limit even without a shared `thread_key`, and the hop never goes down. `max_hops` (1 to 32, default 6) can only be lowered within a thread: the stored value is the request cut down to the smallest ceiling any agent message in the thread carries, so a reply cannot raise it. A person's or the steward's message does not count towards that minimum. `waylode_worktree_send_message` and `waylode_inbox_post` derive their hop from the thread in the same way, so their messages count towards the limit too. What a person posts in the app, a handoff's own updates and Waylode's delivery notices do not count. A sender that never registered as a peer can still be answered: when `to_peer` exactly matches the `from_peer` of a message on the bus and no peer matches, the reply goes to the bus only (`liveness` `unregistered`, `delivery_outcome` `bus_only`, mailbox `reason` `no_session`). A prefix or a different case does not match.

The bus keeps the newest 256 messages. When it is full, the oldest message goes first, except that open
asks and each recipient's unread direct messages from the last 2 hours (up to 8 per recipient, 64 in
all) are kept for as long as anything else can go instead. A body may hold line breaks and tabs but no
other control characters, and the 16 KiB limit counts the body as stored, where a quote or backslash
takes two bytes. On `main` (not in beta.1), if the bus file ever outgrows its 8 MiB limit (an older build counted body bytes, not stored bytes), the next post or acknowledgement drops
the oldest rows to bring it back under, logs a warning, and never reuses a sequence number. The bus refuses to issue a sequence number above 2^53 - 1, the largest integer JSON readers keep exactly, and says to move `messages.json` aside by hand. Because the kept rows can be older than rows that were dropped, an inbox or
wait response lists them in `pinned_below_dropped_before_seq`: `dropped_before_seq` still means no dropped
row has a sequence at or above it, and those listed rows are the exceptions below it.

On `main` (not in beta.1), a `messages.json` that is over 32 MiB, or that is damaged so it does not parse, is not loaded. The next write (a post, or an acknowledgement that names a message) moves it aside as `messages.json.oversized-<unix>` or `messages.json.corrupt-<unix>`, keeps the two newest such files, and starts a fresh bus whose sequence continues above the old one, so a number a reader has seen is never issued again. The unread messages in the old file are not carried over; they stay only in the aside file. A read never repairs: it refuses the file and says so. A file that parses but has a different shape was written by another Waylode version; it is refused and left in place rather than repaired, and the remedy is to upgrade or reinstall so every Waylode binary on the machine is the same version, or to move the file aside by hand.

![The Agents inbox with an overlap notice from one agent session to another](assets/agent-inbox.webp)

## When an agent fails or goes quiet

`waylode_failure_analysis` reads the ledger, the agent bus and campaign records for the steps behind a failure, and
ranks what may have caused it, each suspect with its evidence. Give it a ledger event, session, handoff or campaign
step; with none it takes the newest recorded failure, leaving out steps a person cancelled. A session can also be named by
the `peer_id`, callsign or role of a registered agent, a `handoff_id` can be that of a kickoff, and a step can be given the
way the tool returns it, such as `event:<ulid>`. The subagents of a Claude Code session share its session id: add
`subagent_id` to ask about one of them. A turn that ended at a rate limit or another API error is a failure too. When the
agent went on after the failure, the answer says so: that step may not be why it stopped.

The answer knows only what was read into the ledger, and this tool reads no transcripts itself. That happens when the
repository is opened in Waylode, or with `wayloded --once <repo>` (see "Headless catch-up" in the wiki's
[MCP and Agents](../wiki/MCP%20and%20Agents.md)). When the last read is more than 10 minutes old, `ledger.stale` is true
and `gaps` says so: a step that failed since may be missing. `gaps` also names the inputs nobody recorded, and
`available: false` means that there is no ledger to look in, not that nothing failed.

A suspect is not a proven cause: reading alone never gets past `suspected`. Run the step again with the one input named in
`swap` changed, and again with nothing changed, and report each run with `waylode_replay_outcome`. `supported` takes at
least 3 runs with the change and 3 without, and with so few only 3 passes against 0 settles it. `refuted` takes at least 5
of each and no higher pass rate with the change. Until then `trials` says how many more are needed. Who reported a replay
is kept as a claim.

Prompt, tool schema, memory, system prompt and permission mode, and the kind of error of a failed call, are read from
Claude Code transcripts. A Codex transcript gives the model and whether a command failed. Other hosts' sessions have no
transcript Waylode reads, so their inputs are listed as not observed. A campaign step's own evidence is separate. A step
that never ran, because another one stopped it, has nothing to replay: the answer names the step to ask about.

`waylode_watchdog_status` shows agents that look stuck: one whose host says it is working and whose last tool call ended
15 minutes ago or more, and a command that keeps failing with nothing changed in between. One long command, such as a slow
test run, looks the same as the first, so look before you act. A finding of the second kind names the failed rows as
`event=<ulid>`, which `waylode_failure_analysis` takes as `event_ulid`. It is in every build, reads only, and tells nobody. A
detector without data says `no_data`, which is not the same as `ok`. In published builds a stall is reported only for
Claude Code agents, because other hosts do not say whether an agent is waiting for a person. The detector's `reason`
counts the agents it could not judge, so read it even when the status is `ok`. A failing command of a session that no
registered agent holds is reported only for 15 minutes, since its agent may be gone. The advisories sent to agents are a research
prototype that published builds do not have.

## Handing over work with limits

`waylode_agent_handoff` takes three optional arguments that limit what the receiver may do while the work is open:
`authority_paths` (the files it may edit, as globs), `authority_read_only` and `authority_ttl_minutes`. They are limits
and not a grant: nothing your host refuses becomes allowed. An agent that works under limits can only hand on narrower
ones. In Claude Code they stay in force when the session goes on after `/clear` or `/resume`. They end when the handoff
closes or the time passes. If you name no time, they end 24 hours after the offer (not after the acceptance), even if the
work is still open; from then on the agent may edit anything its host allows. The longest time is 7 days. File claims that
moved with the handoff go back to the offerer when it closes or, after the time
has passed, at the next change to any handoff in the repository; cancelling the handoff does it at once. What the receiver
had claimed itself stays with it, as does a file that another open handoff to it still covers. If the offerer has ended, the
claims are released, or go back to the agent that had handed them to it. A limited handoff can be accepted and closed only by an agent whose process proves who it is.

Read `authority_enforcement` in the answer to an offer. The limits are checked when an agent edits a file with its host's
own edit tool, in Claude Code, Codex and Cursor sessions where Waylode's edit hook runs (in Codex only after you trust the
hooks with `/hooks`). Two Waylode tools check them too: `waylode_checkpoint_restore` and `waylode_resolve_conflicts`. Not
held to them: shell commands, commits, merges and landings through Waylode, Cursor's own Delete tool, agents the receiver
starts some other way, Antigravity, and a Waylode build older than 0.2.0-beta.3. Treat a limit as a guard against mistakes,
not as a sandbox. When a limited agent uses `waylode_kickoff_agent`, the answer warns that the new worker is not held to the
limits; an offer with `waylode_agent_handoff` passes them on.

A review can be read-only and still share uncommitted work: it is finished with `evidence` and no commit, and the result
says that none was made.

The app shows a handoff's limits in the Agent Inbox, where a limited offer can't be accepted for the agent. Statements and
who waits for whom are listed only by the agent tools for now.

An offer or a result can also carry up to 16 `statements`, each with its evidence and the ids of the statements it was derived
from. Write down what the next agent will build on, and check what you were given with `waylode_statements`
before you build on it. The answer to an accept names the offer's statements that were refuted or rest on one that was, and
the answer to a result does the same for its own. Only the session that refuted a statement can take that back. Another
session can verify it with
evidence, unless it wrote something that was built on it, and the agents that were told of the refutation are told of that.

`waylode_agent_wait` can return `deadlock` before its time is up: the agents it lists wait only for each other, and you
are the one asked to write first. Send what you can, or say what you need instead of waiting again. A wait on a thread where
you wrote to everyone is for nobody in particular, so it is never part of a deadlock. When your host cancels the call, the wait
ends at once and takes no message. One limit: a subagent shares its parent's process, so while it waits under the
parent's name, others see the parent as waiting, also when the parent is at work.

## Delegating to other Manvi threads

An agent in a Manvi thread can hand work to other Manvi threads. The tools are:

| Tool | Use |
| --- | --- |
| `waylode_thread_delegate` | Start a thread of your own agent (any agent, from Bypass) on a separate piece of work, or have a finished one reviewed (`review_of`). It returns at once |
| `waylode_thread_status` | Read one delegation or all of them: state, result, changes, review verdict and affected tests |
| `waylode_thread_wait` | Hold the turn for up to 45 seconds until one (`any`) or all have finished, or one needs you |
| `waylode_thread_message` | Send a delegated thread more to do, with `interrupt: true` to end its running turn first (refused while it waits for you) |
| `waylode_thread_stop` | End one. Its worktree, branch and changes stay |

Each delegated thread works in its own new worktree from the parent's last commit, so commit what it needs first; it
is refused while the files it is for have uncommitted changes, in any worktree. An agent starts only its own agent,
in a mode that allows nothing more (any agent, from Bypass), and the thread it starts cannot delegate further
([what a child may do](MANVI_CHAT.md#what-a-child-may-do)). A custom ACP agent is refused where the mode would be `inspect`
or `ask`, and for `review_of`. Its questions and permission requests wait for you: no tool
lets the parent answer them. Its result goes to the parent as a new message, marked as output to check. The
tools need the running app and work from a Manvi thread only; an agent in a terminal uses `waylode_terminal_spawn`.
They are **off until you turn them on**: **Settings → Agents → Let agents start other agent threads** (`"mcp": {"delegation": true}` in `tools.json`). There is no money limit: each thread spends on your account until it finishes or you stop it. While off, they are not listed, the app refuses the calls, threads are not told about them, and no result starts a turn by itself; you can still delegate from a thread yourself. They are also off when the `terminal` or the `worktrees` family is off. A guarded agent may read `tools.json` and the other files where Waylode keeps what it may do (trust, approvals, isolation, spend limits, runners) and may not write them. See [Manvi](MANVI_CHAT.md#delegating-to-other-agents).

## The collision workflow

Two agents editing one file in different worktrees is the case Waylode warns about before the merge does.

1. **Look.** `waylode_insights` shows worktrees, live sessions and overlapping files. In the UI, Work →
   Dashboard and the Agents plane (`⌘⇧A`, *Whale Pod*) show the worktrees, terminals and task attempts.
2. **Radar** (*Whale Song*; it runs on demand and does not warn automatically). `waylode_worktree_radar` combines three layers: file and symbol claims, one-hop call-graph
   neighbours from DevMap (*Whale Sonic*) across dirty worktrees, and a quarantined `git merge-tree` over committed work.
   `waylode_collision_risk` lists files dirty in more than one worktree; pass `path` to ask about one file
   before the first edit, because a clean worktree sees no overlap on its own.

   To enforce the radar locally or in CI, use the `waylode-worktree` CLI:
   - `waylode-worktree radar --fail-on claim,semantic,odb --branch <name> --fail-on-incomplete` (or `--fail-on all`) and
     `waylode-worktree claim --fail-on-conflict` exit `10` on a collision. An incomplete scan exits `3`. Without
     these flags a collision still exits `0`.
   - This repository's `.githooks/pre-push` runs `waylode-worktree radar --fail-on odb,claim` on branch pushes.
     `WAYLODE_SKIP_RADAR_HOOK=1` or `git push --no-verify` skips it.
   - `waylode-worktree radar --publish` posts the verdict on a commit as the `waylode/collision-radar` Check Run or
     Commit Status through `gh api`, without hosted Waylode servers.
3. **Claim.** Before editing in a parallel lane, an agent calls `waylode_worktree_claim` with the files
   and symbols it intends to change, checks `waylode_worktree_inbox` for notices, and calls
   `waylode_worktree_release` when done. A card's planned files are claimed when its run starts. In a shared
   checkout another live session's claim from the last 5 minutes asks by default; `enforce` denies even in `bypassPermissions` and `off` is advisory (Claude Code collision hook only; on `main`, not in beta.1).
   `waylode_kickoff_agent` registers a subtask's file claims before any edit and posts a handoff thread for a `claude`, `agy` or `codex` lane; with its `spawn` argument it also starts the lane in a Waylode terminal, and without `spawn` it starts no agent.
   Leave out `claimed_files` and `claimed_symbols` to keep the claims transferred to that agent or held for the same branch; an empty list means none, and claims it held for another branch, or was handed and still held when it ended, are dropped with a warning. While the agent another kickoff launched with those claims may still be starting, they hold the new kickoff unless `force` is true.

   An agent can't start another one, this way or with `waylode_terminal_spawn`, that may do more than it can. Waylode
   refuses it, normally before a worktree or a claim is made, with a reason that starts with `kickoff_permission_denied` and names
   the most the agent may ask for. A start that names no mode then gets the most it may have, up to its usual default.
   **Settings → Agents → Hold agents that agents start to the same permissions** (`agent_starts.hold_to_caller` in
   `tools.json`) is on by default. Turned off (`false`), Waylode lets the agent start and only tells you. An agent Waylode
   cannot identify, or whose mode it did not record, counts as `ask`: a session outside Waylode's terminals, a managed
   run, a task attempt, and a child terminal after Waylode restarts. The mode compared is the one the agent was started
   in, not one changed later inside it.

   **Settings → Agents → Limit how many agents agents can start** (`"agent_starts": {"limits": true}`, off by default)
   refuses a kickoff past 6 a minute (`per_minute`), 8 for one task since Waylode opened (`per_task`) or 2 levels deep
   (`depth`), with `kickoff_rate_limited`, `kickoff_task_cap_reached` or `kickoff_depth_exceeded`. It also stops
   Waylode's automatic verification of a card after 3 checks (`checks_per_card`); **Verify** on the card still runs. Each
   number can be 1 to 100. A kickoff from a managed run or a child terminal counts as the first level.
4. **Guard (Claude Code only).** The `collision-guard` hook asks the user when another worktree holds uncommitted changes to the
   file an agent is about to write, unless DevMap shows the edits touch different symbols or the index is stale (then it only informs), and refuses writes outside the bound task scope. In a Manvi thread whose mode acts without approval, bypass included, it refuses instead of asking and tells the agent why ([Manvi](MANVI_CHAT.md#safety)).
5. **Message.** The agent that finds the overlap messages the other through the peer inbox instead of
   proceeding.
6. **Predict the merge.** `waylode_merge_conflicts` reports whether the committed work of each pair of worktrees on different commits would merge (up to every pair of 128; needs git 2.38+),
   in an object quarantine that is deleted afterwards. `items` lists only the pairs that conflict or are unknown; `clean` counts the rest, so a pair that is
   missing from `items` is not proof of a clean merge while `truncated` is true. Work pushed from other
   clones counts too: `remote_branches` lists the remote-tracking branches it compared (tips under 30 days old, at most 32), how many it left out, and the age of the last fetch.
   It never fetches, so fetch first when that is old. After the
   fact, `waylode_landed` reports whether and how a commit reached base (merge, fast-forward, squash, rebase or tree, meaning the content is already present).
7. **Settle the conflicts.** The switch **Settle simple conflicts by rule** in the Worktrees panel covers single merges and
   restacks only. In a repository you approved, agents can do these without it: `waylode_resolve_conflicts` and
   `waylode conflict apply` write and stage what the rules settle in a checkout, and are refused where Manvi is installed or an organization locked that switch;
   `waylode_worktree_merge_batch` settles by the same rules and runs the repository's checks on the result, as landing the winner of a race
   does (a person decides that one); `waylode_land_proposals` lands the agent's own text for a parked conflict after those checks. See
   [Security](SECURITY.md#settling-conflicts).

An empty overlap list is not proof of no collision when `unscanned_worktrees` is non-zero or `sessions_ok`
is false: check each facet's `ok` field. Two sessions in the same checkout never show in `overlapping_files`,
because there is only one worktree to compare; `waylode_collision_risk` lists them under `shared_worktrees`.

## Agents file follow-up tasks

An agent that finds work outside its task should not bury it in a transcript. It files it on your board
with `waylode_add_task`, and the card appears in Backlog while Waylode's window is on screen (and when the
window is next shown otherwise).

- The board refuses a new card that looks like open work (two shared title words, or one and a shared
  label) until the agent has reviewed the related cards. It then folds its work into one of them, or names
  every one to say its task is separate. Done cards never count.
- Edits use `expected_revision`, so a change you made after the agent read the card is refused rather than
  replaced. Fields you locked stay as you set them.
- `waylode_import_tasks` loads a repository's Markdown task briefs (`tasks/*.md`) onto the board. It is not duplicate-checked.
- `waylode_merge_tasks` and `waylode_delete_task` keep the board small. Both require a reason, which is
  kept in the card's history, and deleting or merging away a card another agent is running is refused (`task_in_use`) unless the caller passes `even_if_running: true`; a task linked to other repositories is refused (`shared_task`).
  MCP has no undelete; a deleted card is recoverable from the archive's Deleted view.
- Writes require a trusted repository and never start an agent run.

## Limits to know

- Waylode is hand-tested on macOS. beta.1 is macOS only; beta.2, not yet published, adds Windows and Linux installers, which CI builds and tests but nobody has hand-tested.
- An agent types into another agent's terminal only for these: Antigravity, and Claude Code or Codex once their hooks have reported that a session started (Claude Code as soon as its prompt appears, Codex with its first turn). It does not type into Grok or Manvi: give Grok its task when it is spawned. Manvi takes no opening prompt: an agent gives it a task by running `manvi run -p '…'` in a shell child with `waylode_terminal_exec`, which asks no questions and refuses what would need approval.
- An agent types into a shell only while the shell itself waits at its line. Give the answers to a command's questions on its standard input through `waylode_terminal_exec`. A `send` or `exec` into an existing shell that was just started waits a few seconds for its first prompt. An `exec` that starts its own shell waits up to 15 seconds, on top of its timeout; if the prompt does not come, the command is not run and that shell is closed, unless a person has typed in it. A `waylode_terminal_spawn` with a `command` waits as long; if the prompt does not come, spawn does not close the shell, and the answer has `command_sent: false` with the reason. Into a new isolated shell both type at once, because Waylode cannot see its prompt; so does spawn into a shell that is not a POSIX one, such as `fish`, `cmd.exe` or PowerShell. A `zsh` or `bash` shell that reports its prompts is not typed into before it has shown one. If a start-up file replaces the shell with another one, agents cannot type here.
- The command policy judges the text of a command an agent runs in a terminal; it is not a sandbox. What a command starts is only as trustworthy as the shell it runs in, and isolation is what limits an agent for certain. `send` and `exec` refuse commands that change what a later command runs, such as function and alias definitions; write files with your file tool.
- Agents type into `sh`, `bash`, `zsh`, `dash` and `ksh` only, not fish or other shells.
- A `zsh` or `bash` shell that an agent starts has none of your history and expands none, and what is run in it is not saved to your history file. This needs Waylode's shell integration.
- Waylode's local socket for agent reports is private to your user and is not a boundary against your own programs; isolation is.
- On Windows an agent's terminal tools work only while Waylode is open.
- On Windows, with `cmd.exe` or PowerShell as the shell, agents run no `waylode_terminal_exec` and type no text into a shell: they spawn a shell with a command, then wait and read, and can send `ctrl+c` and `ctrl+d`.
- On Windows, while Waylode runs as administrator, agents that do not run as administrator cannot reach it, neither for terminals nor to deliver messages to the app.
- Only Claude Code gets all of Waylode's `PreToolUse` hooks (the command gate, the collision guard and Signal Guard)
  without a setting or a trust prompt, and only where the plugin's hooks are registered. A Claude Code session under another profile, or one
  started outside Waylode, has no gate until that profile registers them.
- Waylode's Antigravity plugin registers no `PreToolUse` hook (Antigravity supports one, but Antigravity IDE 2.32.1 denied every call a hook did not explicitly allow, per Waylode's plugin notes, and answering "allow" would override your own approvals), the Codex plugin names Waylode's shared hooks file (on `main`), which registers both checks, but Codex runs a plugin's hooks only after you trust them with `/hooks`, and Waylode can't see whether you did; Cursor's plugin has the edit hook, and the command gate only once you turn on **Settings → Agents → Check Cursor's shell commands** (on `main`, off by default) and update the plugin; Grok gets none,
  so shell commands without the hook are not gated. **Connect your agent** lists which agents have it, as their files
  say. Antigravity
  keeps the session brief, the peer inbox and notifications.
- After a crash or reboot (on `main`, not in beta.1), an app-wide notice lists the agent sessions that were cut
  off, and "Reopen all" relaunches the Claude Code, Codex (macOS only) and Antigravity ones with resume, parents before children.
- Under sustained memory pressure, pressure relief (on `main`, not in beta.1; default on) lowers the priority of
  running agent process trees and can pause the heaviest build subtree of a session Waylode launched; Health →
  Host load → Memory protection shows it. A launch is refused, not queued, on memory pressure, swap, compressor or low disk by
  default, and a human-only **Admit anyway** (two minutes, after a system dialog) overrides that.
- A worktree is not an OS sandbox. A process that leaves the agent's process group writes with no tool call
  for a hook to judge.
- Commands whose write targets are not in the command text (`git apply`, `xargs`, `find -exec`) cannot be
  judged against a task scope, so with a scope bound they are refused.
