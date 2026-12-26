---
name: terminal
description: Orchestrate scoped child terminal sessions, sub-agents, and split-pane file previews inside Waylode over MCP or waylode-hook term. Use when spawning a child shell or agent (Claude Code, Antigravity, Codex, Manvi, Grok), waiting on semantic idle/needs_input/dev-server URLs, reading secret-redacted 2D output, or opening files side by side.
argument-hint: "[spawn | exec | wait | read | send | close | open-file]"
license: MIT
compatibility: Requires a running Waylode desktop window (macOS, Linux or Windows; the headless build on Linux and Windows has no terminals), a trusted git repository, and caller session credentials (WAYLODE_TERMINAL_SESSION or WAYLODE_SESSION_ID, plus WAYLODE_SESSION_TOKEN; legacy GITPULSE_* aliases also supported) inherited from a Waylode PTY.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode terminal orchestration (Option A)

Coding agents launched inside a Waylode terminal automatically inherit session capability environment variables:

- `WAYLODE_TERMINAL_SESSION` (and `WAYLODE_SESSION_ID`, plus legacy `GITPULSE_*` aliases set to the same value) — the caller's terminal session ID.
- `WAYLODE_SESSION_TOKEN` (plus legacy `GITPULSE_SESSION_TOKEN`) — a 256-bit per-session capability token (`gpst_<64-hex>`), stored only as a `SHA-256` digest in memory and revoked the instant the session exits. Never print, log, or commit `WAYLODE_SESSION_TOKEN` or `GITPULSE_SESSION_TOKEN`.

## Option A lineage boundary

A parent session may **only** `list`, `wait`, `read`, `send`, or `close` child sessions that **it spawned itself** (`parent_session_id == caller_session_id`), except for opt-in read-only repository shells (`include_repo_shells: true` when `allow_agent_shell_reads` is enabled) and guarded repo-scoped idle close (`allow_repo_session: true` on `waylode_terminal_close`, or `waylode_session_teardown` during wrap-up). At most 8 active child sessions may run concurrently per parent (`MAX_CHILDREN_PER_PARENT = 8`). For multi-task parallel fan-out across isolated worktrees, see `waylode:parallel-tasks`.

## MCP tools (preferred)

Pass `repo_path` as an absolute filesystem path on every call. When the MCP server inherits `WAYLODE_TERMINAL_SESSION` (or `WAYLODE_SESSION_ID` / legacy `GITPULSE_*`) and `WAYLODE_SESSION_TOKEN`, `caller_session_id` and `caller_token` may be omitted; otherwise pass them explicitly from your shell environment without echoing the token.

| Tool | Purpose |
| --- | --- |
| `waylode_terminal_exec` | Run a policy-gated command in an owned `'shell'` session (or spawn a fresh shell when `child_session_id` is omitted, with `keep_open` defaulting to `true` or `false` for ephemeral runs), wait for `OSC 133;D` completion/exit, and return secret-redacted output + exact `exit_code`. Supports multiple parallel shells and standalone MCP callers (`mcp-<pid>`). Without `child_session_id`, exec first waits up to 15 seconds, on top of `timeout_ms`, for the new shell's first prompt. If it does not come, the command is not run, the shell is closed and the answer is `child_state_unseen`; a shell a person has typed in is left open and named in the answer. Into a new isolated shell it types at once. Running in an existing session refuses with `child_needs_human_input` or `human_typing_active`, as `waylode_terminal_send` does. It needs a POSIX shell; with `cmd.exe` or PowerShell, the usual shells on Windows, it answers `exec_unsupported`. |
| `waylode_terminal_spawn` | Spawn a scoped child PTY (`launcher`: `"shell"` \| `"claude"` \| `"agy"` \| `"codex"` \| `"manvi"` \| `"grok"`). Supports `name` (parent-scoped alias usable in `wait`/`read`/`send`/`close`/`exec`), `labels` (`["role=reviewer", "wave=1"]`), `outlive_parent` (survive parent exit for pool adoption), `isolate_worktree` / `worktree_branch` (auto-provision an isolated lane worktree), `pool_id` (returns one-time `pool_token` for cross-session handoff), `resume_conversation_id` / `resume_row_id` (resume an earlier agent conversation), plus `cwd`, `command`, `prompt`, `model`, `mode` (`"inspect"` \| `"ask"` \| `"edit"` \| `"auto_review"` \| `"preapproved"`), `settings`, `title`, `split`, `rows`, `cols`. Returns `child_session_id`, `name`, `labels`, `pool_id`, `pool_token`, `ledger_row_id`, `provider_session_id`, `load_warning`, `shared_cwd_warning`, `gate_checked`, `gate_notice`, `baseline_seq`, `command_sent`, and `command_error`. A `command` for a POSIX shell that is not isolated is typed once the shell shows its first prompt, for which spawn waits up to 15 seconds; if `command_sent` is `false`, `command_error` says why and whether the shell is still open. Into any other shell it is typed at once. |
| `waylode_terminal_wait` | Block until single (`child_session_id`) or multiple (`child_session_ids`, `mode: "any" \| "all" \| "ready"`) children exit, finish an `OSC 133;D` command, reach interactive boot readiness (`wait_for_ready: true` with `quiesce_ms`, default `1500` ms — keys on `ESC[?2004h` + hook telemetry + output quiescence), report `OSC 7501` status, stop on a permission prompt (`matched_reason: "needs_input"`), match `pattern`, or expose a loopback `dev_server_url`, bounded by `timeout_ms` (default `10000`, max `60000`). Supports cancellation on abandoned requests. Returns `matched`, `timed_out`, `matched_reason`, `event_seq`, `ended`, `exit_code`, `command_running`, `last_exit_code`, `herdr_status`, and `dev_server_url`. |
| `waylode_terminal_read` | Read up to `max_lines` (default `80`, max `1000`, `64 KiB`), with optional `offset_lines` paging over `2000`-row scrollback, `grep`, and `last_command_only` extraction from the headless `vt100` 2D screen buffer (handling `\r` progress bars, cursor motion, wrapped lines, and alternate screen cleanly). Accepts `child_session_id` or parent-scoped `name` alias. Scrubs secrets and `gpst_` capability tokens (`<redacted>`) before filtering/return. Returns `text`, `lines_returned`, `total_lines`, `offset_lines`, `truncated`, `owned`, `last_command`, `last_command_found`, `ended`, `exit_code`, `command_running`, `last_exit_code`, `herdr_status`, and `dev_server_url`. |
| `waylode_terminal_send` | Send plain-text `input` (automatically bracketed-paste framed `ESC[200~...ESC[201~` + 40 ms settle + `\r` submit when the child enables `?2004h`, serialized atomically on the session input lane) or special `key` (`ctrl+c`, `ctrl+d`, `enter`, `escape`, `tab`, `shift+tab`, `up`, `down`, `left`, `right`) to `child_session_id` or alias `name`. Refuses with `child_needs_human_input`, `human_typing_active`, `child_not_idle` (when `if_idle: true`), or when an agent launcher dropped back to an interactive shell/editor (`zsh`/`vim`). Run commands in a shell with `waylode_terminal_exec`: the command reaches the shell exactly as written. A `send` or `exec` into a shell that was just started first waits a few seconds for its prompt, and a `zsh` or `bash` shell that reports its prompts takes nothing before it has shown one. If a start-up file replaces the shell with another one, agents cannot type here. A `shell` child takes text only while the shell itself waits at its line: with any program in front of it, or when that cannot be told, only `ctrl+c` and `ctrl+d` are sent (`child_state_unseen`), so answer a program's question through `exec`, on the command's standard input (`printf 'y\n' \| cmd`). `send` to a `shell` child takes only a simple line with its Enter (`shell_input_in_pieces`, `shell_input_refused`: no Tab, no `!`, no open quote or bracket, here-document, trailing backslash or pipe, leading `^`, `#` comment, or a second line unless the shell takes a paste) and no key but those two (`shell_key_refused`). `send` and `exec` refuse commands that change what a later command runs, such as function and alias definitions; write files with your file tool. Both need `sh`, `bash`, `zsh`, `dash` or `ksh` (`shell_unsupported`, `exec_unsupported`). Text is typed into an agent only as follows: into `agy`; into `claude` or `codex` once its hooks have reported that a session started (a `claude` child does so when its prompt appears, so it can be spawned without `prompt`; a `codex` child reports only from its first turn, with the Waylode plugin installed and its hooks trusted, so give it its first task in `prompt`); never into `grok` or `manvi` (`child_state_unseen`; Manvi takes no `prompt`, so give it a task with `waylode_terminal_exec` in a `shell` child: `manvi run -p '…'`, one turn that asks nothing and refuses what would need approval). An open permission holds the child (`child_needs_human_input`) until the person or the asking session settles it. Only a `ctrl+c` sent alone goes past these refusals; `ctrl+c` and `ctrl+d` are never followed by Enter. |
| `waylode_terminal_close` | Terminate `child_session_id` (or alias `name`), immediately free its concurrency slot, and close its pane. Optional `allow_repo_session` and `force_busy`. Idempotent on already-exited sessions (`already_ended: true`). Returns `child_session_id` and `already_ended`. |
| `waylode_terminal_list` | List active and ended child sessions owned by this caller (filterable via `label: "role=reviewer"` or `"role"`), returning `name`, `labels`, `outlive_parent`, `pool_id`, `provider_session_id`, `ledger_row_id`, `boot_ready`, `shell_reads_enabled`, `total`, and `children`. |
| `waylode_terminal_adopt_pool` | Adopt a live `outlive_parent` child pool spawned under `pool_id` using its secret `pool_token`, transferring ownership to the calling parent session (for multi-wave / cross-turn continuity). |
| `waylode_terminal_open_file` | Open a repository-relative `path` (at optional 1-based `line` and `column`) in a right-hand `TerminalFilePane` split alongside the caller's terminal pane (`CodeViewer` or `MarkDevViewer`) without stealing keyboard focus (requires running desktop window). |

## What differs on Windows

Windows reports nothing about what runs inside a terminal (no agent hook reports, shell command marks or foreground group), so there:

- `waylode_terminal_send` and `waylode_terminal_exec` into an existing session type only into a POSIX shell with no program running under it, or an `agy` session. Anything else answers `child_state_unseen`; `ctrl+c` is still sent, and the person can answer in the tab. Give a `claude` or `codex` child its whole task in `prompt` when you spawn it.
- `waylode_terminal_exec` answers `exec_unsupported`, and `waylode_terminal_send` of text to a shell answers `shell_unsupported`, unless the shell Waylode starts is a POSIX one; a program started inside it does not change that. On Windows, with `cmd.exe` or PowerShell, use `waylode_terminal_spawn` with `command`, then `wait` and `read`; `ctrl+c` and `ctrl+d` are still sent.
- A shell with a program running counts as busy, so closing or sweeping it needs `force_busy`.
- `wait` does not learn of a `claude` or `codex` permission prompt; it times out.
- Terminals exist only while the app runs.

## CLI fallback (`waylode-hook term`)

Supports `spawn` (`--name`, `--label KEY=VAL`, `--outlive-parent`, `--isolate-worktree`, `--worktree-branch`, `--pool-id`, `--resume-conversation-id`, `--resume-row-id`), `exec`, `open-file`, `list` (`--include-repo-shells`, `--label`), `wait` (`--ids`, `--mode`, `--wait-for-ready`, `--quiesce-ms`), `read`, `send` (`--key`, `--submit`/`--no-submit`, `--if-idle`, `--allow-raw-multiline`), `close`, and `adopt-pool` (`--pool-id`, `--pool-token`). Uses `WAYLODE_TERMINAL_SESSION` + `WAYLODE_SESSION_TOKEN` inside a Waylode PTY or a caller-scoped standalone `ext-<ppid>` identity outside one.

When MCP tools are unavailable in a subshell, invoke `waylode-hook term`, which reads session credentials from the process environment without exposing them in argv:

```sh
waylode-hook term exec --command "cargo test --lib" --timeout-ms 25000
waylode-hook term spawn --launcher agy --name worker-1 --label role=reviewer --isolate-worktree --mode edit --title "Worker 1"
waylode-hook term wait --child worker-1 --wait-for-ready --quiesce-ms 1500 --timeout-ms 30000
waylode-hook term wait --ids worker-1,worker-2,worker-3 --mode all --timeout-ms 60000
waylode-hook term read worker-1 --max-lines 80
waylode-hook term send worker-1 --input "Audit the diff in src/" --if-idle
waylode-hook term close worker-1
waylode-hook term list --label role=reviewer
waylode-hook term adopt-pool --pool-id workers --pool-token "$POOL_TOKEN"
waylode-hook term open-file src/main.rs --line 42
```

`waylode-mcp call waylode_terminal_* --write ...` acts for `WAYLODE_TERMINAL_SESSION` inside a Waylode terminal. Outside one, each call gets a fresh `mcp-<pid>` caller, so only self-contained calls (`waylode_terminal_exec` with `keep_open: false`, or `waylode_terminal_open_file`) are useful there. `waylode-hook term` outside a Waylode terminal acts for its parent shell (`ext-<ppid>`), so commands in one shell script share the same child.

## Workflow guidelines

0. **Shell execution, paging, and opt-in shell reads:** Use `waylode_terminal_exec` for bounded commands across fresh or persistent parallel shells without polling. Pass `max_lines` (up to `1000`, `64 KiB`), `offset_lines`, `grep`, or `last_command_only: true` on `waylode_terminal_read`. User-opened repository `"shell"` tabs can be inspected read-only (`owned: false`) with `waylode_terminal_list` (`include_repo_shells: true`), `waylode_terminal_wait`, and `waylode_terminal_read` only when `allow_agent_shell_reads` is enabled in Settings → Agents.
1. **Event-driven waiting:** After `waylode_terminal_spawn` or `waylode_terminal_send`, call `waylode_terminal_wait` (with `wait_for_idle: true` when waiting for an agent prompt to settle) rather than looping on `sleep` + `read`. Inspect `matched_reason` (`"ended"`, `"herdr_status"`, `"needs_input"`, `"command_finished"`, `"pattern"`, `"dev_server_ready"`, or `"timeout"`).
1a. **Prefer the agent launcher over a shell.** To run another agent (Antigravity `agy`, Claude Code, Codex, Manvi, Grok), spawn it with `launcher: "agy"` (or the matching launcher) and pass `prompt`, `mode`, `model`, and `settings` as arguments (`manvi` takes no `prompt`: launch it bare and type into its terminal). Never spawn `launcher: "shell"` and hand-run `agy --mode …` or `claude`: Waylode then cannot identify the agent, applies no launch policy, and its permission prompts look like a busy shell.
1b. **Watch for a child that needs the user.** When `waylode_terminal_wait` returns `matched_reason: "needs_input"`, the child is stopped on a permission dialog or question only the user can answer: read the screen with `waylode_terminal_read` and tell the user which tab (`title` and `child_session_id`) needs them and what it is asking. Never approve a permission prompt via `waylode_terminal_send`.
1c. **Allow rules must match the exact command shape.** A settings file's allow rule matches the command as written (`git -C <path> log` is not matched by `Bash(git log:*)`). Match the allow rule to the exact shape the brief mandates, or instruct the child to use the allowed shape.
2. **Honest gate telemetry:** On `spawn` and `send`, inspect `gate_checked` and `gate_notice` — if the policy sidecar was unreachable, `gate_checked` is `false` (also when nothing was judged, as for a key or an agent child) rather than silently claiming a clean check.
3. **Side-by-side context:** Use `waylode_terminal_open_file` when surfacing plans, diffs, or failing source lines so the user sees the exact line beside the terminal session.
4. **Parallel worktree fan-out:** Pair `waylode_worktree_create` (nested or sibling layout) with `waylode_host_load` and `waylode_terminal_spawn` (or `waylode_kickoff_agent`) — see `waylode:parallel-tasks`.
