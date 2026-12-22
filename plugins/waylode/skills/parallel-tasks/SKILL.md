---
name: parallel-tasks
description: Orchestrate multi-agent parallel execution across Waylode tasks — partition cards by DevMap blast radius and collision radar, cap concurrency by host load, isolate worktrees, spawn workers via kickoff or terminal launchers, coordinate over A2A, bridge to DevCouncil verification, and hand off to commit-and-merge or wrap-up.
argument-hint: "[audit | task [id] | build | land] [focus]"
license: MIT
compatibility: Requires waylode-mcp on PATH, a running Waylode desktop window on macOS for terminal/kickoff spawning, a trusted git repository, and optionally devmap/devcouncil/manvi.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Parallel tasks and multi-agent fan-out

Run multiple coding agents in parallel across isolated worktrees without file collisions, host overload, or lost state. Pass the absolute `repo_path` on every `waylode_*` and `devmap_*` call.

## Modes

- **`build [focus]` (default):** pick ready tasks matching `focus` (or top priority), partition into non-overlapping waves, execute in parallel, and stop before merging to the default branch.
- **`task [id]`:** run one card end-to-end (pick the highest-priority ready card if `id` is omitted).
- **`audit [focus]`:** read-only multi-slice codebase audit; file grouped findings as board cards via `waylode:tasks` without changing code.
- **`land`:** hand off directly to `waylode:wrap-up` (which runs `waylode:commit-and-merge`, `waylode:merge-train`, optional `waylode:merge-prs`, session teardown, and pruning).

## 1. Preflight and load-aware concurrency budget

Before every wave:

1. Call `waylode_insights`, `waylode_sessions`, and `waylode_worktree_radar`. Check every facet's `ok` / `truncated` / `unscanned_worktrees` field — an unscanned facet is unknown, never clean.
2. Call `waylode_host_load` (`repo_path`):
   - Inspect `tier` (`clear` | `elevated` | `severe`), `binding`, `defer_background`, `recommended_max_workers`, and `disk_free_bytes`.
   - Cap wave concurrency at `min(recommended_max_workers, MAX_CHILDREN_PER_PARENT)` (`MAX_CHILDREN_PER_PARENT = 8`; typical cap is 2–4 workers on `clear`, 1–2 on `elevated`, and **0 new spawns** when `tier == "severe"` or `defer_background == true`). Follow `waylode:load`.
3. Register yourself as coordinator via `waylode_agent_register` (`role: "coordinator"`) so workers can discover and message you (see `waylode:a2a`).

## 2. Pick and partition tasks into disjoint waves

1. Page through `waylode_list_tasks` and also check `waylode_task_view` (which surfaces **both** profile `workbench.sqlite` board tasks in `board` and per-repo `.devcouncil/state.sqlite` leases/gaps/runs).
2. Read shortlisted cards with `waylode_get_task` (up to 4 in parallel). Never assign work from titles alone.
3. Exclude cards that are `done`, archived, already `in_progress` under another live session, blocked on an owner decision, or colliding with dirty/claimed files in `waylode_collision_risk` / `waylode_worktree_radar`.
4. Order by priority (`0` urgent first), severity, then dependencies.
5. Partition each wave by file ownership AND blast radius:
   - Run `devmap_impact` and `devmap_affected_tests` on each candidate's planned files/symbols.
   - Put tasks with overlapping files or tight call-graph coupling into **sequential waves**, never the same wave.

## 3. Isolate a worktree per task

Each parallel worker gets its own branch and worktree (see `waylode:worktrees`):

1. Create the lane with `waylode_worktree_create`:
   - Pass `branch` (e.g., `task/<slug>`), `share_cache: true` (CoW dependency/build caches), `zero_copy: true` (fast DevMap base pointer + delta overlay), optional `sparse_paths` for monorepo cones, and `layout` (`"nested"` or `"sibling"` — `waylode_terminal_spawn` accepts `cwd` in any registered git worktree of the same repository).
   - If the worktree already exists and its DevMap overlay lags, refresh with `waylode_worktree_overlay_sync`.
2. Record the lane's planned file/symbol scope with `waylode_worktree_claim` (`claimed_files`, `claimed_symbols`) so `waylode_worktree_radar` and `waylode_collision_risk` warn other sessions immediately.

## 4. Spawn parallel workers

Choose the launch path that matches the task:

### Path A — Task-bound kickoff (`waylode_kickoff_agent`)

Use when launching directly from a Waylode board card (accepts both internal `ft-*` `item_id` and external `gp-*` `task_id` slugs):

- Pass `repo_path`, `task_id`, `branch`, `isolate_worktree: true` (default), `spawn: "terminal" | "managed"`, and `permission_mode` (`"edit"` default for implementation; `"auto_review"`, `"preapproved"`, `"ask"`, or `"inspect"` for read-only review — `"inspect"` strips write tools).
- Read the returned `worktree_path` and `run_id` so you can track the worker in `waylode_sessions` and `waylode_agent_peers`.

### Path B — Scoped child PTY (`waylode_terminal_spawn`)

Use when spawning custom worker slices (implementer, adversarial tester, reviewer) from inside a Waylode terminal:

- Pass `launcher` (`"claude"` | `"agy"` | `"codex"` | `"manvi"` | `"grok"`), `cwd` (the worker's worktree path), `prompt` (refused for `"manvi"`, whose terminal takes no opening prompt; a prompt for any other launcher is passed after `--` or as a flag value, never as a bare option), `model` (note: `model` is refused for `"manvi"`), `mode` (`"edit"` | `"ask"` | `"inspect"` — `"bypass"` is refused over MCP), optional repo-relative `settings`, and `title`.
- **Mandatory Guideline 1a (`waylode:terminal`):** NEVER spawn `launcher: "shell"` and hand-run `agy`, `claude`, or `codex` as a shell command. Always use the dedicated agent `launcher` so Waylode tracks session identity, launch policy, and `needs_input` prompts.

**Every worker brief MUST state:**
1. Use DevMap (`devmap_search`, `devmap_impact`, `devmap_affected_tests`) and Waylode Insights (`waylode_insights`, `waylode_collision_risk`) first.
2. Exact owned paths, strict exclusions (sibling lanes' paths), and acceptance criteria.
3. Commit in-scope changes by path inside its own worktree (`waylode_worktree_commit`), never `git add -A`, and never `git push`.
4. Notify the coordinator via `waylode_agent_send` (or `waylode_worktree_send_message` for interface changes) when blocked or finished.

## 5. Coordinate and monitor fan-in

- **Child PTYs:** call `waylode_terminal_wait` (never `sleep`-poll).
  - If `matched_reason == "needs_input"` (Guideline 1b), call `waylode_terminal_read` to inspect the question/permission prompt and escalate to the user with the tab `title` and `child_session_id`. **Never** approve a permission prompt via `waylode_terminal_send`.
  - When a child finishes (`"ended"` or `"herdr_status": "idle"`/`"done"`), read its summary with `waylode_terminal_read`, verify its commits, and release its slot with `waylode_terminal_close`.
- **External / kickoff peers:** use bounded `<= 45s` `waylode_agent_wait` or read-only `waylode_agent_peek` loops (`since_seq`), checking `waylode_sessions` and `waylode_inbox_read` between iterations (see `waylode:a2a`).
- **Interface changes:** broadcast breaking signatures or shared-contract updates with `waylode_agent_send` (`to_peer: "all"` or `to_peers`) and `waylode_worktree_send_message`.

## 6. Verify, bridge to DevCouncil, and complete cards

1. **Review & blast radius:** inspect each worker's diff with `devmap_impact` and `waylode_provenance`; check pairwise conflicts across the wave with `waylode_merge_conflicts`.
2. **DevCouncil bridge (when repo is DevCouncil-managed):** check `gates.mode` and `waylode_task_view`. When DevCouncil task leases or `devcouncil_verify_task` (`dcverify`) govern the repository, run verification through DevCouncil and include its verdict in the card summary rather than duplicating verification logic.
3. **Update board cards (`waylode:tasks`):** call `waylode_complete_task` with `expected_revision` and verification evidence (`status: "done"` only after required verification passed; `"review"` when human review is needed).
4. **Release wave coordination state:** release finished lane claims (`waylode_worktree_release`), withdraw resolved asks (`waylode_inbox_withdraw`), and audit multi-lane convergence with `waylode_campaign_audit`.
5. **Landing:** never merge to the default branch during `build`. Hand verified wave branches to `waylode:commit-and-merge` (or `waylode:wrap-up` for full wind-down, session teardown, and pruning).

## Stop and ask the owner before

- Destructive data/schema migrations, public API/CLI/MCP contract breaks, or major dependency upgrades.
- Any `git push`, force-push, history rewrite, or remote branch deletion.
- Merging into the default branch (handled by `waylode:commit-and-merge` / `waylode:wrap-up` with explicit plan approval).
- Deleting or merging a board card the user authored, or resolving an item listed under owner decisions.

## Headless Best-of-N Races (Daemon RPC)

When running competitive Best-of-N candidate races headlessly via `wayloded --listen`:
- Inspect active races with `waylode_best_of_n_list` and compare candidates (including ephemeral dirty-worktree snapshots) with `waylode_best_of_n_compare`.
- Start consented races (`claude` / `codex`) with `waylode_best_of_n_start`, record finished external runs (`succeeded`, `failed` or `cancelled`) with `waylode_best_of_n_record_run`, and re-verify candidates with `waylode_best_of_n_verify`. Verification is the repository's own; a race starts from the current HEAD.
- Promote the winner with `waylode_best_of_n_promote` or cancel / retry losing-lane cleanup with `waylode_best_of_n_cancel` (both require explicit user approval).
