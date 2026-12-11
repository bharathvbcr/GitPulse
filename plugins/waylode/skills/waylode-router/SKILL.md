---
name: waylode-router
description: Compact on-demand router for Waylode plugin skills and MCP tool profiles. Load this lightweight index first, then open only the specific Waylode skill needed for the current task.
argument-hint: "[insights | collisions | worktrees | tasks | a2a | terminal | load | merge]"
license: MIT
compatibility: Requires waylode-mcp on PATH (or via MCP host config) and an absolute git repository path.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode skill router

Load this compact router instead of preloading every skill in `plugins/waylode/skills/`. Open only the skill that matches your current task.

## MCP tool profiles (`WAYLODE_MCP_PROFILE`)

`waylode-mcp` defaults to `full` when `WAYLODE_MCP_PROFILE` is unset. Set `WAYLODE_MCP_PROFILE` to keep the advertised tool surface lean:

- `core`: Everyday repository orientation and tasks (`waylode_insights`, `waylode_sessions`, `waylode_status`, `waylode_active_changes`, `waylode_collision_risk`, `waylode_change_context`, `waylode_host_load`, `waylode_task_view`, `waylode_list_tasks`, `waylode_get_task`, `waylode_add_task`, `waylode_complete_task`, plus embedded `devmap_*`).
- `worktree`: `core` plus worktree lifecycle, stacks, checkpoints, file claims, inbox, and A2A coordination tools.
- `review`: Read-only inspection, provenance, landed changes, ledger events, merge conflicts, campaign audit, and `waylode_codeintel_*` / `devmap_*`.
- `full`: Complete canonical catalog.

Pair with `WAYLODE_MCP_NO_DEVMAP=1` whenever standalone `devmap mcp` is already registered in the same host.

## On-demand skill map

| Intent | Load skill | Primary entry tool |
| --- | --- | --- |
| First look at repo state, sessions, changes, or MCP catalog | `plugins/waylode/skills/insights/SKILL.md` | `waylode_insights` |
| Overlapping edits, dirty files, or file-claim locks | `plugins/waylode/skills/collisions/SKILL.md` | `waylode_collision_risk` |
| Peer agent messaging, handoffs, and inbox waits | `plugins/waylode/skills/a2a/SKILL.md` | `waylode_agent_peers` |
| Fanning out independent tasks across parallel lanes | `plugins/waylode/skills/parallel-tasks/SKILL.md` | `waylode_kickoff_agent` |
| Creating, isolating, checkpointing, or restacking worktrees | `plugins/waylode/skills/worktrees/SKILL.md` | `waylode_worktree_create` |
| Reading or mutating the repository task board | `plugins/waylode/skills/tasks/SKILL.md` | `waylode_list_tasks` |
| Spawning or driving Waylode desktop terminal sessions | `plugins/waylode/skills/terminal/SKILL.md` | `waylode_terminal_list` |
| Checking host CPU/RAM pressure before scaling concurrency | `plugins/waylode/skills/load/SKILL.md` | `waylode_host_load` |
| Committing and landing a verified worktree branch | `plugins/waylode/skills/commit-and-merge/SKILL.md` | `waylode_worktree_commit` |
| Merging multiple branches or bisecting a failing train | `plugins/waylode/skills/merge-train/SKILL.md` | `waylode_worktree_merge_batch` |
| Merging pull requests cleanly | `plugins/waylode/skills/merge-prs/SKILL.md` | `waylode_land_proposals` |
| Draining sessions, releasing claims, and wrapping up | `plugins/waylode/skills/wrap-up/SKILL.md` | `waylode_session_teardown` |
