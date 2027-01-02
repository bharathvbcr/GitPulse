# MCP and Agents

`waylode-mcp` (legacy alias `gitpulse-mcp`) is Waylode's control plane for coding agents. Its read tools (`readOnlyHint: true`) never mutate git or task state: they never check out a branch, write a repository file, or take a task lease. Its writes are strictly restricted to the task-board tools, the `waylode_worktree_*` lifecycle and lane-coordination tools, and the PR/checkpoint/session tools below, all gated behind explicit repository trust (`repository_trust::require`) and the Manvi policy harness (`harness::guard_command` for git mutations). Legacy `gitpulse_*` tool calls canonicalize to `waylode_*` before schema validation, and setting `WAYLODE_MCP_EXPOSE_LEGACY=1` advertises the 97 deprecated `gitpulse_*` aliases in `tools/list` when a host requires explicit listing.

It exposes Waylode-owned surfaces (worktrees, ledger, collisions) and selected **DevCouncil** modules (in-process DevMap code graph, task/lease reads). Policy and agent hosting go through **Manvi**, not this server.

Protocol: [MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) (`server/discover`, per-request `_meta`, cacheable `tools/list`). Legacy `initialize` (2024-11-05 / 2025-11-25) still works.

## Connect an agent (app install)

Open **Settings → Agents → Connect your agent**. It is also the setup wizard's last step and the first-run card. It shows a plan first and changes nothing until you confirm. On confirm it:

- symlinks the app's bundled `waylode-mcp` and `waylode-hook` into `~/.local/bin` (plus legacy `gitpulse-mcp` / `gitpulse-hook` compat links where needed), never overwriting a file or a link that points elsewhere;
- registers the `waylode` server with Claude Code (`claude mcp add --scope user waylode -- <full path>`) and Codex (`codex mcp add waylode -- <full path>`) through their own CLIs.

An existing different registration or link is left alone. The plan shows the commands to switch it yourself (remove, then add). No source checkout or Rust toolchain is needed.

**Plugin or direct registration, not both.** If the Waylode Claude Code plugin is installed, it already provides the `waylode` server and the hooks, so Connect marks the Claude Code registration as done instead of adding a second one. The plugin starts `waylode-mcp` and `waylode-hook` by bare name, so `~/.local/bin` must be on the `PATH` of the shell Claude Code starts from. Connect does not install the plugin or the hooks:

```sh
claude plugin marketplace add bharathvbcr/WayLode
claude plugin install waylode@waylode
```

**Copy setup prompt** (same panel) gives your agent the same steps to run itself. Use it if you run Claude Code with a non-default `CLAUDE_CONFIG_DIR`, because Connect runs the `claude` CLI with its default profile.

The hook is the binary that fails quietly. A client that cannot spawn the server shows a failed MCP connection; a host that cannot spawn a hook records a non-blocking error and runs the tool call anyway, so an absent `waylode-hook` leaves the collision guard and command gate permanently disabled while every session looks normal.

### Settings copy buttons

The packaged app also carries `plugins/waylode/` in `Contents/Resources/plugin`. The Agents card in Settings resolves `waylode-mcp` and `waylode-hook` beside the app, says `not reachable` for a hook binary it cannot find, and warns when either is not on `PATH`. Its `.codex-plugin/plugin.json`, `.mcp.json` and `hooks.json` buttons copy the manifests with those absolute paths filled in, for a client you wire by hand instead of using Connect. In the copied `hooks.json` the collision guard and command gate refuse the call when the binary is missing, and session start says the hooks are off.

### Upgrading from `bun run mcp:install`

`bun run mcp:install` is for a source checkout only: it `cargo install`s the binaries into `~/.cargo/bin` and records the source digest `bun run mcp:doctor` compares against. If you ran it before and now use the app, `~/.cargo/bin/waylode-mcp` and `waylode-hook` (or older `gitpulse-mcp` / `gitpulse-hook` copies) may shadow the app's copies on `PATH`, and an existing registration may point at the cargo copy. Connect leaves those alone and shows them. To switch to the app's copies, run `cargo uninstall waylode` (and `cargo uninstall gitpulse` for pre-rename installs) and the remove/add commands the plan shows. If you develop Waylode from source, keep the cargo copies, re-run `bun run mcp:install` after pulling, and use `bun run mcp:doctor`, which reports each binary separately as **absent**, **unresponsive**, **stale** or **matching** and exits non-zero if either is missing.

### Install from a source checkout

```sh
bun run mcp:install
bun run mcp:doctor
```

`mcp:install` puts this tree's `waylode-mcp` **and** `waylode-hook` on `PATH`. Both are required.

Portable MCP config (`plugins/waylode/.mcp.json`):

```json
{
  "mcpServers": {
    "waylode": {
      "type": "stdio",
      "command": "waylode-mcp"
    }
  }
}
```

## Hooks

`plugins/waylode/hooks/hooks.json` registers nineteen hooks across twelve lifecycle events (including `WorktreeCreate` and `WorktreeRemove` via `plugins/waylode/hooks/waylode-worktree.sh`), all spawning `waylode-hook`:

| Event | Subcommand | What it does |
| --- | --- | --- |
| `PreToolUse` on `Edit` / `MultiEdit` / `Write` / `NotebookEdit` | `collision-guard` | Escalates to the user (`ask`) when another worktree holds uncommitted changes to the same file, or refuses (`deny`) when outside the bound task scope. |
| `PreToolUse` on `Bash` | `command-gate` | Refuses (`deny`) a command the Manvi harness blocks, such as a force push or an out-of-scope file write. |
| `SessionStart` | `session-brief`, `peer-inbox` | Adds a repository snapshot (asking the running Waylode app first before scanning worktrees directly) and unread peer inbox messages to the session's context. |
| `WorktreeCreate`, `WorktreeRemove` | `worktree-create`, `worktree-remove` | Creates or removes Claude Code `.claude/worktrees/<name>` checkouts through Waylode's CoW cache, `.worktreeinclude`, `post_create` hook, and DevMap clone path, falling back to plain `git` when untrusted or unavailable. |
| `Notification`, one entry per matcher | `notify <matcher>` | Tells a running Waylode that this agent wants the user, and why. |
| `StopFailure` | `notify error` | Same, for a turn that ended on an error. |
| `PermissionRequest`, `PostToolUse` and `PostToolUseFailure`, `UserPromptSubmit`, `Stop`, `SessionEnd` | `notify permission_request`, `tool_finished`, `prompt_submitted`, `turn_finished`, `session_ended` (plus `peer-inbox` on `PostToolUse` and `UserPromptSubmit`) | State reports for a running Waylode: an approval is pending or a turn finished, and the resolutions that clear them (the user answered, a tool ran, the session ended), plus synchronous peer-inbox delivery. |
| `Stop`, a second entry with `asyncRewake` and a 1800 s timeout | `deliver` | Waits, in the background, for a message a person previewed and confirmed in Waylode's **Send to agent**, and wakes the idle session with it (exit 2, text on stderr). |

**Cursor (`plugins/waylode/hooks/cursor-hooks.json`):** the shipped file runs `peer-inbox` and, before an edit, `collision-guard`. With **Settings → Agents → Check Cursor's shell commands** on (off by default; `cursor_command_gate` in `tools.json`), Waylode writes one more `preToolUse` entry into its Cursor plugin, `waylode-hook command-gate cursor-plugin` on `^(Shell|Bash)$`, the next time you update the plugin from **Connect your agent**. Turning the setting off silences that entry at once. The same page lists which agents have the command check, as their files say; it can't see whether an agent ran it.

**Codex:** its plugin names the hooks file in the table above, so it registers both checks, and Codex runs them only after you trust them with `/hooks`.

**Antigravity (`plugins/waylode-agy/hooks.json` and `plugins/waylode/hooks.json`):** Antigravity IDE 2.32.1 denied any `PreToolUse` tool call whose hook returned `{}` without `"decision":"allow"`, and answering `"allow"` would override the user's own approval settings. Waylode therefore registers **no `PreToolUse` hooks** (`collision-guard` or `command-gate`) for Antigravity; Antigravity keeps `SessionStart` (`session-brief`, `peer-inbox`), `PreInvocation` (`peer-inbox`), `PostInvocation` (`peer-inbox`), `PostToolUse` (`notify tool_finished`), and `Stop` (`stop-or-notify`), and informational hook notices without a permission decision render as `{"reason": ...}` rather than `{"decision": "ask"}`.

The reason travels as the subcommand's argument, not in the payload: the hook reference documents `Notification`'s matchers (`permission_prompt`, `idle_prompt`, `agent_needs_input`, `agent_completed`, `elicitation_dialog`, `elicitation_url_dialog`) but publishes no input field naming which one fired. Registering one entry per matcher makes the reason a fact about which hook the host chose to run rather than a string parsed out of a message.

Four properties are deliberate:

- **No hook ever answers `allow`.** An approval Waylode did not earn would override the user's own permission rules. The gate can refuse or escalate; it cannot wave anything through.
- **Every hook exits 0, except one deliberate case.** Exit 2 blocks a tool call whatever the JSON says, and a hook that crashed must never be the reason an edit is refused. Failures degrade to "no decision". The exception is `deliver`: it is registered on `Stop` with `asyncRewake`, where Claude Code runs it in the background and wakes the session on exit 2, so exit 2 there is a delivered message and blocks nothing. Every failure of it, and a timeout, is still exit 0.
- **A check that could not run says so.** Anything that did not scan, scanned partially, or could not reach the harness emits a `systemMessage` naming the gap, rather than the silence that means "clean".
- **`notify` is the one exception, because it is not a check.** Waylode being closed is its ordinary case, and a `systemMessage` on every turn would be noise the user cannot act on. Where an undelivered report is visible instead is **Settings → Notifications → Agent session notifications**, which reports whether the socket is listening and how many reports it has accepted — a place a user looks when they wonder why nothing arrives, not one that interrupts them when they do not.

### The notification socket

`notify` writes one small JSON report to a Unix socket in Waylode's own configuration directory (`agent-notify.sock`; `WAYLODE_NOTIFY_SOCKET` and legacy `GITPULSE_NOTIFY_SOCKET` override the path, `WAYLODE_SESSION_ID` / `GITPULSE_SESSION_ID` names the terminal tab it is running in). It exists only while Waylode is running and only while **Accept reports from agent hooks** is on; it is not a platform Waylode offers on Windows, which has no Unix socket.

- The directory is `0700` and the socket `0600`, and every peer's uid is checked — a connection whose uid cannot be read is refused, not trusted.
- A report is a closed vocabulary: a protocol version, one of twelve event names, one of six agent names, and an optional session key, working directory and message. Anything else is refused and counted.
- Reports are rate limited and coalesced per session alongside every other signal, and the most a report can do is raise a banner and focus a terminal tab.
- The budget is 1.5 s, well inside a host's own hook timeout, and a socket that is not there costs the turn nothing.
- **A reply that misses its bound is counted, not retried, for every event.** The hook gives up at the budget (300 ms for `SessionEnd`, the report that clears a pending approval; 1.5 s for the rest) and abandons the send; the report may or may not have arrived. The socket has its own deadline of 1.5 s for every event, so for the events other than `SessionEnd` the two are the same length and for `SessionEnd` the outer budget is the shorter; whichever of the two ends the wait is the same outcome and the same single count. A peer that answered and closed (a bridge at capacity writes its refusal and closes without reading the report) is read for its reply, and a reply that was read decides the outcome however the read then ended: Linux follows the reply with a connection reset and macOS with end of stream, and the refusal is reported as itself on both. A peer that closed with nothing to say is counted the same way: no reply came, so the report is not confirmed delivered. A worker thread that panicked or could not start is reported as that, at warn, and not counted. The hook process counts it in `dropped` / `dropped_scope` (`this_process`), the shape the ledger uses for its own drops, and says so on stderr. A hook is a one-shot process, so that count is that run's and nothing wider; what reaches a person is the record each miss also appends, one line (`{"v":1,"at":<unix ms>,"event":...,"session":...}`, event name and time only) to `<socket path>.drops` beside the socket the hook resolved. A record that cannot be written adds "not recorded: ..." to the stderr line and changes nothing else. The app reads it in `alerts::status()` (current file and `.prev`; it renames the file to `.prev` above 32 KiB, the hook stops appending at 64 KiB) and Settings shows "N hook reports in the last 7 days got no reply from Waylode in time" apart from the refused-report count, and never as "lost": the app may have applied a report the hook stopped waiting for.

Where the transport does not exist (Windows has no Unix socket), `notify` reports `unsupported` once per invocation at info and exits 0, before it looks for a configuration directory, so an unset `APPDATA` is not a warning. That is a third outcome, not a delivery and not a failure; the bridge is not offered on Windows (ft-959d4d26).

Off macOS the report would have nowhere to go even if the socket existed: desktop notifications are a macOS implementation, and every other platform's arm returns `unsupported`. The hooks stay installed and harmless, and Waylode says so rather than offering a switch that does nothing. See [platform coverage](https://github.com/bharathvbcr/WayLode/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md#platform-coverage).

The command gate runs without a bound task scope, so it reaches the hard rungs (force-push, destructive commands) and not the scope rungs. That is a smaller gate than the desktop app's, and a real one.

### What the task-scope fence covers, and what it does not

In a checkout bound to a task, both hooks judge writes against the task's plan. The edges, each decided rather than forgotten:

- **Argument-writing commands.** The harness reads redirections and the files `sed -i`, `tee`, `cp`, `mv`, `rm`, `truncate`, `touch`, `dd of=`, `perl -i`, `install`, `ln`, `rsync` and `patch FILE` write, and judges each with the same file gate an `Edit` meets: against a plan that excludes the file they are refused as `scope.unplanned`. A write whose target is not in the command text (`git apply`, anything run through `xargs`, `find -exec`) cannot be judged against a scope, so with a scope bound it is refused as `command.substitution` with a reason naming the declared scope. This needs a Manvi whose DevCouncil is at or after `ec26e906`; an older harness reads only the first four programs and allows the rest. Reading a program's write targets is the harness's job (DevCouncil `policy`), and a second parser here would drift from it, so Waylode does not fence them itself. The hook sends every command to the harness unaltered with the bound scope (one unit test covers every program above), so fencing one more is a harness change and nothing here changes. `tests/hook_scope_fence.rs` drives the real binary and fails when one stops being refused.
- **A file in another checkout (outside the session's cwd checkout).** The file tools judge the checkout that owns the file, found by walking up from the file's nearest existing ancestor (the file may not exist yet; both sides are canonicalised). A session bound to a declared task scope that writes into another checkout of the same repository (the main checkout or a sibling worktree) is refused as `scope.other_checkout`: a plan names files of the checkout it is bound to, so the same relative spelling in the plan never authorises another checkout's file. A session with no binding is held to the owning checkout's own binding, and the collision scan runs against the owning checkout, so a sibling that holds the file dirty is named. A file in an unrelated repository is judged by that repository's own binding and collision rows; the session's task says nothing about it. A file outside every Git repository keeps the "did NOT run ... not inside the worktree" notice, and so does a file whose owner or repository could not be determined (with the reason), never a clean pass. A file under the cwd checkout is judged as before, including one inside a worktree nested in it. This is covered by non-ignored unit tests in `src/hooks/mod.rs`; `tests/hook_scope_fence.rs` is the ignored real-harness run.
- **Descendants that escape.** A process that leaves the agent's process group (a daemonised child, `setsid`) writes with no tool call for a hook to judge. Hooks judge calls, not processes; Waylode reaps what it launched and reports what it cannot, and does not claim more.
- **A second profile or an agent Waylode did not launch.** The fence exists only where the plugin's hooks are registered. An agent under another Claude profile, or one started outside Waylode, has none, and nothing here can fence it. The task binding is per checkout, so such an agent is judged the moment its profile registers the hooks: Settings -> MCP copies a `hooks.json` with absolute paths for that.

## Package layout

One canonical package: [`plugins/waylode/`](https://github.com/bharathvbcr/WayLode/tree/main/plugins/waylode) (and Antigravity bundle under `plugins/waylode-agy/`):

- Codex: `.codex-plugin/plugin.json` + `.mcp.json`
- Cursor: `.cursor-plugin/plugin.json` (identity and logo only; no hooks entry, because Cursor's documented plugin `hooks/hooks.json` is a different format from ours and the fields ours rely on are undocumented there: [plugin hooks per agent host](https://github.com/bharathvbcr/WayLode/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md#plugin-hooks-per-agent-host))
- Claude Code compatibility files
- Agent Plugins 1.0 manifests
- Shared `skills/`

## Tools

Pass an **absolute** `repo_path` on every call. `waylode-mcp` exposes **119 tools** on `main` (`106 waylode_*` + `13 devmap_*`, or 106 with `WAYLODE_MCP_NO_DEVMAP=1`); all 106 `waylode_*` tools also accept legacy `gitpulse_*` names (and `WAYLODE_MCP_EXPOSE_LEGACY=1` advertises the deprecated aliases in `tools/list`).

| Tool | When |
| --- | --- |
| `waylode_insights` | First look at a repo (includes `agents.live` per-worktree running sessions and `served_by` when answered from the running app's shared reads) |
| `waylode_sessions` | Who is running here, which session is me (`is_caller`), `run_id`, and live `state` (`working`/`blocked`/`done`/`idle`/`unknown`) without spawning `git` |
| `waylode_status` | Narrower: ledger + worktrees + codeintel |
| `waylode_change_context` | About to edit one worktree |
| `waylode_collision_risk` | Parallel agents or several worktrees |
| `waylode_active_changes` | File list, not just counts |
| `waylode_merge_conflicts` | Whether the worktrees' committed work would merge, pair by pair (`items` lists the pairs that are `conflict`, with paths, or `unknown`, with a reason; `clean` counts the others; detached worktrees included). Read-only: the merge runs in an object quarantine deleted afterwards. `ok: false` with `truncated` above 8128 pairs: the counts are a floor, and a pair that is not listed may be unchecked |
| `waylode_ledger_events` | Policy verdicts and recorded mutations |
| `waylode_task_view` | DevCouncil tasks/leases, when a store exists |
| `waylode_codeintel_search`, `waylode_codeintel_impact`, `waylode_codeintel_dependencies`, `waylode_codeintel_trace`, `waylode_codeintel_dead_symbols`, `waylode_codeintel_suspects`, `waylode_codeintel_blast` | In-process DevMap code graph (`StackedStore` zero-copy worktree readers via `stack_lease.json`, sealed `0444` `base.sqlite`, and lazy `delta.sqlite`; legacy `base_store_ref.json` is retired and refused), including working-tree/revision-range change-set blast radius (`waylode_codeintel_blast`). The same graph is also served by the 13 `devmap_*` tools on this server: `devmap_status`, `devmap_search`, `devmap_dependencies`, `devmap_impact`, `devmap_trace`, `devmap_neighbors`, `devmap_dead_symbols`, `devmap_clones`, `devmap_preview`, `devmap_explore`, `devmap_affected_tests`, `devmap_ask_evidence`, and `devmap_blast`. `devmap_preview` intentionally returns `available: false` in `waylode-mcp` (*"preview requires the parse frontend; gitpulse-mcp is parser-free. Use `devmap preview` or the global `devmap mcp` server"*). |
| `waylode_launch_preflight`, `waylode_plan_wave_batch` | Read-only (`readOnlyHint: true`) launch safety and parallel wave planning: check a planned worktree or agent launch against lane claims, dirty checkouts, 1-hop call-graph links and merge conflicts (`waylode_launch_preflight`), and compute deterministic conflict-free wave batches for up to 20 candidate tasks from their declared files and symbols and 1-hop CSR call-graph links (`waylode_plan_wave_batch`; without DevMap it uses files and symbols alone and says so in `degraded`) |
| `waylode_worktree_inbox` / `_radar` | Read-only (`readOnlyHint: true`) parallel-agent coordination: read direct/broadcast messages from `<git-common-dir>/gitpulse/lanes/messages.json` since `since_seq`, or run the 3-layer collision radar (file/symbol claims + 1-hop CSR call-graph neighbor hazards + quarantined `git merge-tree`) |
| `waylode_worktree_create` / `_switch` / `_isolate` / `_overlay_sync` / `waylode_worktree_commit` | Trust- and harness-gated worktree lifecycle: create full, `--zero-copy` (`StackedStore`), or DevMap-expanded `--cone` sparse worktrees (`candidate_files`/`candidate_symbols`/`task_id` are checked against the other lanes first; the finding is advice in `preflight`, and refuses only with `require_preflight`, which `force` + `override_reason` overrides on record); locate or create branch checkouts (`_switch` makes the same check when `create_if_missing: true`); provision CoW dependency caches and DevMap state (results report what happened: `cache_shared`, `devmap_outcome`, `overlay_error` and `problems` name any part that failed, and a failing `execute_command` still returns the worktree it ran in); synchronize uncommitted files into per-worktree `StackedStore` `delta.sqlite` overlays via Tree-sitter extraction (`_overlay_sync`); and create scoped, policy-gated, secret-scanned commits inside a worktree (`waylode_worktree_commit`) |
| `waylode_worktree_claim` / `_release` / `_send_message`, `waylode_claim_transfer` | Trust-gated `<git-common-dir>/gitpulse/lanes/` coordination: atomically claim/release files and symbols (`.bus.lock`), transfer claims atomically between peers (`waylode_claim_transfer`), and send bounded (16 KiB) direct or broadcast handoff/interface-change messages |
| `waylode_worktree_merge` / `waylode_worktree_merge_batch` / `_prune`, `waylode_land_proposals` | Destructive (`destructiveHint: true`), trust- and harness-gated integration and cleanup: single-lane ODB-quarantined squash or merge-commit (`waylode_worktree_merge`), DevMap-planned AIMD batched Land Queue landing of 1..=32 parallel worktree lanes into `target_branch` with optional `verify_in_scratch` (`waylode_worktree_merge_batch`), conflict resolution proposal management under `refs/gitpulse/proposals/` (`waylode_land_proposals`), and 6-point verified worktree/branch pruning (`waylode_worktree_prune`). With `remove_worktree: true` (off by default) merge then tears down the source worktree and branch, if the branch has not moved and the worktree is still clean. That teardown terminates any process still running inside the worktree, with no opt-in, and a failed termination is not reported; pass `remove_worktree: false` to keep the worktree. Prune skips worktrees with a live process inside unless `reap_processes: true` opts in |
| `waylode_resolve_conflicts` | Trust- and harness-gated: show what fixed rules make of each conflicted file in a checkout, then, with `apply: true` and the revisions that preview returned, write and stage those files. It leaves a file edited since the merge, a binary, deleted or submodule conflict, and a file with its own merge driver, and says why. Where Manvi is installed it refuses `apply`, and the person settles the file in the app. A merge or restack of one branch uses these rules only when the person turned that on in the app; `waylode_worktree_merge_batch` tries them whatever that says, and always runs the checks on what they settled |
| `waylode_pr_list`, `waylode_pr_view`, `waylode_pr_checks`, `waylode_pr_preflight`, `waylode_pr_triage`, `waylode_pr_order`, `waylode_merge_queue_plan` | Read-only PR and merge-queue inspection/planning: list PRs with CI/review metadata (`waylode_pr_list`), view single-PR metadata and Check Runs (`waylode_pr_view`), inspect Check Runs and optional failure annotations/logs (`waylode_pr_checks`), run local-first preflight checks in an `ObjectQuarantine` (`waylode_pr_preflight`), run local-first single or batch risk triage (`waylode_pr_triage`), compute cross-PR conflict and DevMap topological merge order (`waylode_pr_order`), and plan N-by-N local merge queues across 1..=32 branches/worktrees (`waylode_merge_queue_plan`) |
| `waylode_pr_create`, `waylode_pr_review`, `waylode_pr_merge` | Trust- and harness-gated GitHub PR mutations via `gh`: create a PR from the current branch without pushing implicitly (`waylode_pr_create`), submit an approve/comment/request_changes review (`waylode_pr_review`), and merge a PR pinned to `head_oid` with `--match-head-commit` and fail-closed local preflight (`waylode_pr_merge`) |
| `waylode_turn_checkpoints`, `waylode_checkpoint_restore` | Inspect opt-in turn checkpoints under `refs/gitpulse/turns/` (`waylode_turn_checkpoints`) and restore a turn checkpoint (recording a pre-restore `refs/gitpulse/ops/` undo snapshot first) or list Git op snapshots (`waylode_checkpoint_restore`); undoing a whole operation is left to a person in the app |
| `waylode_list_tasks` / `_get_task` | Read the Waylode task board and a task's brief |
| `waylode_add_task` / `_import_tasks` / `_complete_task` | Trust-gated task-board writes: file a task, import a `tasks/` folder, mark the launched task done |
| `waylode_delete_task` / `_merge_tasks` | Destructive board writes (both end in the store's soft delete) and annotated `destructiveHint: true` |
| `waylode_provenance` | Verification freshness for a commit, and where it sits relative to the base (`landed_on_base`, `ahead`, `behind`). `verified` is true only when the commit's verification note records a pass of the whole suite; `confidence` is null (and `verified` false) when there is no note or the note records a failure, an affected-tests-only pass (`passed-affected`) or an unrecognised verdict, which `verification.verdict` names. Other text of a note arrives framed as untrusted content. A verification is keyed to the commit's sha and does not survive a rewrite: a rebased, amended or squashed commit is a new commit with none, even when `waylode_landed` finds its work on the base |
| `waylode_landed` | Whether a commit's work reached a base, and how (`ff`, `merge`, `squash`, `rebase`, `tree`). `landed: false` only when absence is provable; otherwise null with a `reason` (`partial_clone_fetch_required`, `search_depth_exceeded`, `content_not_provable`, ...). `reverted` is true only when a revert commit is found by ancestry; `landed_at` comes from the base branch's own reflog (never `HEAD`'s). Never writes to the repository: the content comparison (`git merge-tree --write-tree`) runs in a quarantined object directory deleted afterwards |
| `waylode_host_load` | Read-only snapshot of machine pressure, memory/swap/disk/thermal readings, governor admission tier, pressure-relief supervisor status, and `recommended_max_workers` for throttling parallel fan-out |
| `waylode_browser_open` | Ask the running desktop app over the single-instance mailbox to open a local address in a supervised Browser session (refuses untrusted repos and non-loopback URLs) |
| `waylode_terminal_spawn` / `_open_file` / `_list` / `_wait` / `_read` / `_send` / `_close` / `waylode_terminal_adopt_pool` | Supervised PTY sessions inside Waylode's terminal dock: spawn shells and agents (`model` and `mode` for `claude`, `agy`, `codex` and `grok`, `settings` for `claude` only) or open files (`_open_file`), list, wait on output/exit, read bounded buffers, send input, close, and adopt an `outlive_parent` worker pool using its one-time `pool_token` (`waylode_terminal_adopt_pool`) |
| `waylode_thread_delegate`, `waylode_thread_status`, `waylode_thread_wait`, `waylode_thread_message`, `waylode_thread_stop` | From a Manvi thread only: hand work or a review to other Manvi threads, each in a worktree of its own, read or wait for their results, send them more, and stop them. Results also arrive in the parent thread on their own; only the person answers a delegated thread's requests |
| `waylode_kickoff_agent`, `waylode_agent_register` / `waylode_agent_deregister` / `_peers` / `_send` / `_inbox` / `_wait`, `waylode_session_teardown` | Orchestrate supervised agent sessions (`waylode_kickoff_agent`), manage peer registrations and bounded peer-to-peer A2A messaging across worktrees (including idempotent wrap-up deregistration via `waylode_agent_deregister`), and safely tear down idle/kickoff terminal sessions or managed runs on wrap-up (`waylode_session_teardown`) |
| `waylode_inbox_post`, `waylode_inbox_read`, `waylode_inbox_answer`, `waylode_inbox_withdraw` | Persistent structured asks for any MCP client: post an ask, read open/answered threads, answer an open ask (`waylode_inbox_answer`), or withdraw an ask resolved independently (`waylode_inbox_withdraw`) |
| `waylode_campaign_audit` | Inspect cross-worktree campaign readiness, active sessions, and lane state |
| `waylode_wait_graph` | An answer does not come: who waits for whom, and which agents wait only for each other (`deadlocks`, and who should write first) |
| `waylode_statements`, `waylode_statement_review` | Before building on what another agent stated in a handoff or result: who checked it, and whether it rests on something refuted (`tainted`). A different session records `verified` or `refuted` with evidence; nobody can review their own, and only who refuted a statement can take that back |
| `waylode_failure_analysis`, `waylode_replay_outcome` | A step failed and the reason is not plain: ranked suspects with evidence and a list of what was not recorded. A suspect is not a proven cause until replays that change one input support it, and the second tool records those. It knows only what was read into the ledger and says when that was too long ago (see [Headless catch-up](#headless-catch-up)) |
| `waylode_watchdog_status` | An agent has gone quiet or repeats itself: stalls and retry loops, read-only. `no_data` means there was nothing to judge. In published builds only Claude Code agents are judged for stalls; `reason` counts the others |

Prompts: `waylode_preflight`, `waylode_collision_triage`, `waylode_handoff`, `waylode_session_brief` (legacy `gitpulse_*` prompt names also resolve).

Resources use `waylode://<facet>{+repo_path}` (with `gitpulse://` accepted as a legacy alias); `waylode://server/manifest` describes the surface.

## Honesty rules the server already enforces

- Unscanned worktrees are counted, never implied clean.
- A missing or schema-mismatched code graph is `available: false` with a reason, not an empty hit list.
- Treat `walk_incomplete` / truncation fields as "floor, not complete" — the same honesty rule the Diff and Map panels enforce.
- Agent worktrees are recognised from `/.<agent>/worktrees/` layout, never from a branch name.
- Read every facet's `ok` / `error` / `available` field. Empty + `ok: false` means the check did not run.
- A ledger answer (`waylode_ledger_events`, the `ledger` resource, the `ledger` facet of `waylode_status` and `waylode_insights`) says how current it is. `as_of` is when the newest row was appended (null for an empty or unreadable ledger). `last_catch_up` is when a catch-up pass last completed, with the method in `last_catch_up_basis`: `catch_up_state` (a pass persisted it), `newest_row` (a lower bound from the newest row), or `none`. `stale: true` means no catch-up or recorded event within `stale_after_secs` (600): nothing launches `wayloded` for you, so a stale ledger is often just un-ingested. `catch_up` carries what the last passes covered, including `skipped_lines` and `transcripts_unlisted`.
- `recording` is true only for a process that is writing the ledger. The MCP server only reads, so it reports `recording: false` with `recording_state: "readable"`; `"unknown"` means no ledger or one that could not be opened. `dropped` counts appends dropped by the answering process only (`dropped_scope: "this_process"`): 0 from a reader is not "nothing was dropped anywhere".
- `caveat` / `caveat_code` (`legacy_ledger_unconsolidated`) on the ledger tool and resource, and `error` on the status facets, mean a sibling worktree still holds its own ledger: open the repository in Waylode to consolidate. Rows recorded there are not in the answer.
- `waylode_change_context` names the ledger it read in `ledger_freshness` (same fields; `as_of` is the one to cite).

## Headless catch-up

When the GUI is closed, `wayloded` (legacy alias `gitpulsed`) can still append attribution (transcripts, reflog) to the ledger:

```sh
wayloded --interval 300 /path/to/repo
```

It serves no MCP requests (that is `waylode-mcp`'s job) and never takes a lease. See [[Architecture]].

### PR Orchestration & Task Symbol Scope Tools

- `waylode_pr_sync`: Sync pull request metadata and refs for local PR orchestration.
- `waylode_pr_list_refs`: List tracked pull request refs and branch heads for the active repository.
- `waylode_pr_cluster`: Partition open pull requests into conflict clusters for wave-based merging.
- `waylode_pr_plan_dry_run`: Run a dry-run merge plan across clustered pull requests without mutating the working tree.
- `waylode_pr_execute_plan`: Execute a verified PR merge plan with preflight guards. The `approval_receipt` must contain the whole `plan_hash`; a shortened hash is refused.
- `waylode_set_task_symbols`: Persist structured planned symbol scopes for a task in `dc-store`.

A merge plan skips a pull request while the one it is stacked on, or one its code depends on, is skipped, and while it is in a dependency cycle. The code dependencies are a guess that DevMap makes. A person can ignore them in Waylode, under **Remote > Merge Queue & Orchestration**. The MCP tools and `wl pr` take no such choice: they refuse `dependency_policy` and `--dependency-policy`, and they cannot execute a plan that was made with it.

### Best-of-N Race Tools (via `wayloded --listen`)

- `waylode_best_of_n_list`: List a trusted repository's Best-of-N races and their status.
- `waylode_best_of_n_compare`: Compare a race's candidates, with uncommitted changes and verification status.

A person starts, verifies, promotes and cancels races in Waylode, under **Tasks > Campaigns & Races**. Over MCP, the daemon and `wl best-of-n` those actions are always refused. Campaigns are also started and landed only there; MCP and the command line have no way to do either.
