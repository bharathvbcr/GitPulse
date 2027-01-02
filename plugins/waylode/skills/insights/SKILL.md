---
name: insights
description: Read Waylode repository insights over MCP — worktrees, live agent sessions, uncommitted changes, collision radar, ledger verdicts, code intelligence, and MCP prompts. Use before editing a checkout, when parallel agents are in flight, or when asked what is happening in a Waylode-managed repo.
argument-hint: "[status | sessions | collisions | changes]"
license: MIT
compatibility: Requires waylode-mcp on PATH and an absolute git repository path.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode insights

Waylode's `waylode-mcp` server exposes **119 canonical tools** (**106 `waylode_*`** + **13 `devmap_*`**) and **4 MCP Prompts** (**68** read-only tools with `readOnlyHint: true`, and **51** mutating tools — **42** non-destructive and **9** destructive). Set `WAYLODE_MCP_NO_DEVMAP=1` (legacy `GITPULSE_MCP_NO_DEVMAP=1`) when standalone `devmap mcp` is already loaded to suppress the 13 embedded `devmap_*` tools and expose only the **106 `waylode_*`** tools without tool-name collisions. Legacy `gitpulse_*` tool aliases are accepted silently (or advertised when `WAYLODE_MCP_EXPOSE_LEGACY=1`). Five of them, `waylode_thread_*`, are listed only once delegation by agents is turned on, which is off by default.

Read-only tools never touch git or task state: they create and migrate nothing. All mutating and destructive tools except the host-wide `waylode_awake_session` require the repository to be **trusted** in Waylode, and git mutations additionally run through `harness::guard_command`. `waylode_awake_session` has no repository to trust; instead it is refused until the person turns on the `awake` tool family (`"mcp": {"awake": true}` in `tools.json`), which starts off. Read-only tools also answer a repository that is *inert* (its own Git setup runs no program), except the agent-to-agent reads (`waylode_agent_peers`, `waylode_agent_peek`, `waylode_agent_status`) and the task board's reads (`waylode_list_tasks`, `waylode_get_task`) and `waylode_stack_restack`, the Best-of-N reads and the pull request reads, which need trust. A trust refusal (`REPOSITORY_TRUST_REQUIRED` or `untrusted_repository`) is the person's step: relay its text, do not retry, and never run `waylode-mcp trust` yourself. Destructive tools (`waylode_delete_task`, `waylode_merge_tasks`, `waylode_worktree_prune`, `waylode_worktree_merge`, `waylode_worktree_merge_batch`, `waylode_checkpoint_restore`, `waylode_session_teardown`, `waylode_pr_merge`, `waylode_pr_execute_plan`) are marked `destructiveHint: true`.

It surfaces Waylode-owned facts and selected **DevCouncil** modules (in-process DevMap). Policy and managed agent hosting go through **Manvi**, not this server.

## Before you edit

1. Call `waylode_insights` with the absolute `repo_path` (or invoke the `waylode_preflight` / `waylode_session_brief` MCP prompt).
2. Read every facet's `ok` / `error` / `available` field. An empty list with `ok: false` means the check did not run — not that the repository is clean.
3. If `collisions.overlapping_files > 0`, `collisions.unscanned_worktrees > 0`, or `collisions.shared_worktree_files > 0`, call `waylode_collision_risk` and `waylode_change_context` for the worktree you are about to touch.
4. Prefer `waylode_change_context` over guessing the branch, dirty files, or parked merge/rebase of a worktree.

## Complete tool and prompt map

### Repository insights, collisions, and history (read-only)

| Tool | When |
| --- | --- |
| `waylode_insights` | First look at a repo: worktrees, agents, collisions, ledger, and code-graph health; `coordination` has live peers, jobs, open handoffs, your unread mail and agents of other hosts with their age |
| `waylode_sessions` | Live sessions (`is_caller`, `run_id`, `tree`, `task_id`, `state`: `working`/`blocked`/`done`/`idle`/`unknown`, `state_source`, `state_age_s`) without spawning git |
| `waylode_change_context` | Inspect one worktree's branch, dirty files, and parked merge/rebase before editing |
| `waylode_collision_risk` | Overlapping dirty files across worktrees and shared checkouts (`path` for single-file pre-edit checks) |
| `waylode_active_changes` | Detailed uncommitted file list, with the `head_oid`, `branch` and `captured_at_ms` it was read at |
| `waylode_merge_conflicts` | Pairwise ODB-quarantined conflict matrix of worktrees and recent remote-tracking branches (`remote_branches`, as last fetched; it never fetches) (`items` lists `conflict` with paths and `unknown`, `clean` is a count; `not_tried` counts pairs the time ran out for; `truncated` above 8128 pairs) |
| `waylode_status` | Narrower status snapshot (ledger + worktrees + codeintel) |
| `waylode_ledger_events` | Policy verdicts and recorded mutations |
| `waylode_provenance` | Verification freshness for a commit (`verified`, `confidence`, `verification.verdict`, `landed_on_base`, `ahead`, `behind`) |
| `waylode_landed` | Whether a commit reached a base (`ff`, `merge`, `squash`, `rebase`, `tree`, `reverted`, `landed_at`) |
| `waylode_turn_checkpoints` | Read-only list of per-turn worktree snapshots or bounded patch by `id` |
| `waylode_host_load` | Host load tier, binding resource, `defer_background`, `recommended_max_workers`, and governor relief state (see `waylode:load`) |
| `waylode_awake_status` | Host-wide Keep Awake state (macOS): session, lid/battery/thermal readings, sudoers and LaunchAgent backstop readiness, waiting audio outputs, throttled browsers; `repo_path` optional and ignored |
| `waylode_campaign_audit` | Multi-lane campaign health, convergence, and stalled-lane audit (see `waylode:worktrees`) |
| `waylode_failure_analysis` | Why a step, session, handoff or campaign step failed: suspects with evidence, most likely first, and `gaps` for what nobody recorded. Call it before you try the same again; with no selector it takes the newest recorded failure, and `subagent_id` picks one subagent of a session. It knows only what was read into the ledger: when `ledger.stale` is true, a step that failed a moment ago may not be in it. A suspect is not a proven cause, and no suspects does not mean nothing went wrong (read `note` and `available`) |
| `waylode_replay_outcome` (write) | Report one replay of a failure, run with one input changed or with nothing changed (`baseline: true`). Record the failed runs too: only enough of both makes a suspect `supported` or `refuted`, and `trials` says how many are missing |
| `waylode_watchdog_status` | Which agents look stuck: stalls, and commands that fail again and again. Call it when an agent has gone quiet. `no_data` is not `ok`, and a finding is a reason to look, not proof (see `waylode:collisions`) |

### Code intelligence (`waylode_codeintel_*` & embedded `devmap_*`)

| Tool | When |
| --- | --- |
| `waylode_codeintel_search`, `waylode_codeintel_impact`, `waylode_codeintel_dependencies`, `waylode_codeintel_trace`, `waylode_codeintel_dead_symbols`, `waylode_codeintel_suspects`, `waylode_codeintel_blast` | In-process DevMap symbol search, callers/impact, dependencies, shortest call trace, dead symbols, regression suspects, and change-set blast radius |
| `devmap_status`, `devmap_search`, `devmap_dependencies`, `devmap_impact`, `devmap_trace`, `devmap_neighbors`, `devmap_dead_symbols`, `devmap_clones`, `devmap_preview`, `devmap_explore`, `devmap_affected_tests`, `devmap_ask_evidence`, `devmap_blast` | Embedded DevMap parity (13 tools: suppressed when `WAYLODE_MCP_NO_DEVMAP=1` is set alongside standalone `devmap mcp`) |

### Worktrees, stacks, commits, landing, and checkpoints (see `waylode:worktrees`, `waylode:collisions`, `waylode:commit-and-merge`)

| Tool | Kind | Purpose |
| --- | --- | --- |
| `waylode_worktree_radar`, `waylode_worktree_inbox`, `waylode_stack_info`, `waylode_stack_restack` | read | 3-layer collision radar, lane bus reader (`next_since_seq`), branch stack topology, and a stack restack proposal (changes nothing; the person restacks) |
| `waylode_worktree_create`, `waylode_worktree_switch`, `waylode_worktree_isolate`, `waylode_worktree_overlay_sync`, `waylode_worktree_commit`, `waylode_land_proposals` | write | Create/switch/isolate worktrees, sync DevMap overlays, scoped secret-gated commits, and conflict land proposals |
| `waylode_worktree_claim`, `waylode_worktree_release`, `waylode_worktree_send_message` | write | Pre-edit file/symbol lane claims, release, and lane bus notices |
| `waylode_worktree_merge`, `waylode_worktree_merge_batch`, `waylode_worktree_prune`, `waylode_checkpoint_restore` | destructive | Single-branch guarded merge, batched `LandQueue` merge, 6-point verified prune, and turn checkpoint restore |

### Best-of-N races (read-only, via `wayloded --listen`)

| Tool | When |
| --- | --- |
| `waylode_best_of_n_list`, `waylode_best_of_n_compare` | A repository's races with their status, and one race's candidates side by side. A person starts, verifies, promotes and cancels races in Waylode (**Tasks > Campaigns & Races**); no tool does, and calls that try are refused |

### A2A peer messaging and structured inbox (see `waylode:a2a`)

| Tool | Kind | Purpose |
| --- | --- | --- |
| `waylode_agent_peers`, `waylode_agent_peek`, `waylode_agent_status`, `waylode_wait_graph`, `waylode_statements`, `waylode_inbox_read` | read | Discover peers (with a `discovery` report plus `skill` and `provider` filters), non-destructive inbox peek (`acked: false`), per-message delivery receipts read from `lanes/receipts.json` (mailbox state, readers, expiry notices), who waits for whom and whether it is a deadlock, the statements agents made in handoffs and who checked them, and read structured inbox `threads`, `lanes`, `peers`, and `handoffs` |
| `waylode_agent_register`, `waylode_agent_send`, `waylode_agent_inbox`, `waylode_agent_wait`, `waylode_agent_handoff`, `waylode_agent_result`, `waylode_statement_review`, `waylode_claim_transfer`, `waylode_agent_deregister`, `waylode_inbox_post`, `waylode_inbox_answer`, `waylode_inbox_withdraw` | write | Peer registration, direct/multi-peer/broadcast (`to_peer: "all"`) A2A messaging, ack drain, bounded `<=45s` waits, one structured work handoff tool (`waylode_agent_handoff`, an `action` lifecycle over one durable record) with verified results (`waylode_agent_result`), a verdict on another session's statement (`waylode_statement_review`), atomic claim transfers, deregister, and structured asks |

### Task board, parallel kickoff, terminals, and browser (see `waylode:tasks`, `waylode:parallel-tasks`, `waylode:terminal`, `waylode:wrap-up`)

| Tool | Kind | Purpose |
| --- | --- | --- |
| `waylode_list_tasks`, `waylode_get_task`, `waylode_task_view` | read | Board cards, canonical briefs, and unified board + `.devcouncil/state.sqlite` lease/evidence view |
| `waylode_add_task`, `waylode_import_tasks`, `waylode_complete_task` | write | File, bulk-import, and evidence-gated completion of board cards |
| `waylode_delete_task`, `waylode_merge_tasks` | destructive | Soft-delete or fold duplicate cards with recorded reason |
| `waylode_kickoff_agent` | write | Provision isolated worktree (`isolate_worktree: true`) and launch a terminal or Manvi managed run (`permission_mode` default `"edit"`, or less if you may do less) for a task |
| `waylode_terminal_spawn`, `waylode_terminal_exec`, `waylode_terminal_wait`, `waylode_terminal_read`, `waylode_terminal_send`, `waylode_terminal_close`, `waylode_terminal_list`, `waylode_terminal_open_file` | write/read | Option A scoped child terminal/agent orchestration and split-pane file preview |
| `waylode_thread_status`, `waylode_thread_wait` | read | From a Manvi thread: the state, result, changes, review verdict and affected tests of the threads you delegated, and a wait of up to 45 s for them. Results arrive on their own, so neither is for polling |
| `waylode_thread_delegate`, `waylode_thread_message`, `waylode_thread_stop` | write | From a Manvi thread, once the person turns on delegation by agents (all five `waylode_thread_*` tools; off by default): hand separate work, or a review (`review_of`), to another Manvi thread of your own agent (any agent only if this thread runs in Bypass), in a worktree of its own; send it more; stop it (see `waylode:parallel-tasks`) |
| `waylode_session_teardown` | destructive | Safely wind down single or idle repo sessions, stop managed runs, deregister peers, and release lanes (`dry_run: true` first) |
| `waylode_browser_open` | write | Open/reload a loopback URL (`localhost`, `127.0.0.0/8`, `[::1]`) in Waylode's Browser pane (macOS); the person opens other pages themselves |
| `waylode_awake_session` | write | Start, extend, or end the running app's host-wide Keep Awake session (`action`: `start`/`extend`/`end`, optional `duration_secs`, `auto_agents`, `screen_awake`) over its single-instance mailbox; macOS only, refused when Waylode is not running or while the `awake` tool family is off (the default), and not repository-scoped |

### MCP Prompts (user-invocable templates)

| Prompt | Arguments | Embedded facets |
| --- | --- | --- |
| `waylode_preflight` | `repo_path` | `context`, `collisions`, `elsewhere` — run before the first edit of a session |
| `waylode_collision_triage` | `repo_path` | `collisions` — triage overlapping dirty files across worktrees and shared checkouts |
| `waylode_handoff` | `repo_path` | `context`, `changes` — summarize a worktree's in-flight state for the next agent or human |
| `waylode_session_brief` | `repo_path` | `insights` — full repository snapshot with unavailable facets called out explicitly |

## Host load

Call `waylode_host_load` (or read the SessionStart brief's `host load:` line) before heavy builds or parallel agent launches. When a read returns `deferred: true` with `retry_after_ms`, or a command is refused for load, follow `waylode:load`.

## When the MCP tools are not available

If the MCP connection is missing or dropped, the same `waylode-mcp` binary answers one-shot commands from the shell (legacy `gitpulse_*` tool names and `gitpulse://` URIs also resolve):

```sh
waylode-mcp tools                             # catalog, one line each, read or write
waylode-mcp describe waylode_insights         # description and input schema
waylode-mcp call waylode_insights repo_path=/abs/repo
waylode-mcp call waylode_collision_risk repo_path=/abs/repo path=src/lib.rs --compact
waylode-mcp call waylode_agent_send --write repo_path=/abs/repo from_peer=claude:coord to_peers='["codex-1","agy-1"]' body='Ready'
printf '{"repo_path":"/abs/repo","from_peer":"claude:coord","to_peers":["codex-1"],"body":"Ready"}\n' | waylode-mcp call waylode_agent_send --write --json -
waylode-mcp read waylode://server/manifest    # resources and URI templates
waylode-mcp read waylode://status/abs/repo    # repo facets: status, peers, threads, handoffs, radar, blast
# Also: waylode://peers{+repo_path}, waylode://threads{+repo_path}, waylode://handoffs{+repo_path},
#       waylode://radar{+repo_path}, waylode://blast{+repo_path}
```

`call` runs the server's own in-process validation, trust, and policy gates. Non-read-only tools require `--write`. Pass `repo_path` explicitly as a literal absolute path (never `$PWD`), pass array arguments as JSON-quoted values (e.g. `to_peers='[...]'`), or pass a full JSON object via `--json -` on stdin.

| Exit | Meaning |
| --- | --- |
| `0` | Tool answered with no incompleteness flag (still inspect each facet) |
| `1` | Tool error, schema refusal, or panic |
| `2` | Bad CLI usage or mutating tool called without `--write` |
| `3` | Incomplete answer (`ok: false`, `<facet>_ok: false`, `available: false`, non-empty `error` or `claims_error`, `claims_truncated: true`, nonzero `worktrees_unscanned` or `unscanned_worktrees`, non-empty `scan_errors`, `deferred: true`, `truncated: true`, `deadline_expired: true`, `walk_incomplete`, or size cut). Partial JSON is still printed; read its error fields |
| `4` | Timed out (`--timeout-ms`, default 60s read / 600s write). Outcome of a write is unknown — read state back before retrying |

**Large repositories and `waylode_worktree_create`:** a one-shot `--write` create may hit the 600s CLI timeout while an inline DevMap build (`BUILD_DEADLINE = 900s`) finishes. Do not blindly retry — inspect `git worktree list` and `waylode_worktree_radar`, then run `waylode_worktree_overlay_sync` or `devmap build --manifest` inside the created worktree if its index still needs refresh.

**Permissions:** never broadly allowlist `waylode-mcp call` or `Bash(waylode-mcp:*)` — `--write` turns destructive MCP tools into Bash commands. Leave `--write` calls to prompt.

**Which binary runs:** check `command -v waylode-mcp` and `waylode-mcp --version`. If an older copy shadows `~/.cargo/bin` or `~/.local/bin`, run `bun run mcp:doctor` to inspect every host and binary.

## Honesty rules enforced by the server

- Unscanned worktrees are counted, never implied clean.
- A missing code graph is `available: false` with a reason, not an empty hit list.
- Agent worktrees are recognised from `/.<agent>/worktrees/` layout, never from a branch name.
- `agents.ok: false` means the listing failed; `agents.truncated: true` means counts are a floor.
- `agents.live` lists live processes across Claude Code, Codex, Antigravity, DevCouncil, and Manvi; any kind with `ok: false` is unknown, not zero.
- `waylode_sessions` spawns no git and reports `is_caller`, `run_id`, `tree`, `task_id`, `state`, `state_source`, and `state_age_s` (bounded by `cap`, `total`, `returned`, `truncated`).

Pass `repo_path` as an absolute filesystem path on every call. Protocol: MCP `2026-07-28`.