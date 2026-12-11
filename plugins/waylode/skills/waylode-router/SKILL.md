---
name: waylode-router
description: Compact Waylode skill router for IDE hosts running the lean MCP core profile. Routes repository insights, collision checks, worktree orchestration, A2A coordination, task board, and merge workflows to specialized Waylode skills on demand.
license: MIT
compatibility: Requires waylode-mcp (profile core or full) and an absolute git repository path.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode Router

This host connects to `waylode-mcp` with a lean tool profile (`WAYLODE_MCP_PROFILE=core`) to keep prompt context small. Always pass the repository's absolute `repo_path` on repository-scoped calls.

## Core workflow

1. Call `waylode_insights` before editing to inspect worktrees, live agent sessions, uncommitted changes, collisions, and code-graph health. Check each facet's `ok` / `available` flag before treating an empty list as clean.
2. Call `waylode_collision_risk` and `waylode_change_context` before touching files another worktree may hold. Use `waylode_worktree_claim` and `waylode_worktree_release` to coordinate file ownership.
3. Call `waylode_codeintel_search`, `waylode_codeintel_impact`, `waylode_codeintel_dependencies`, and `waylode_codeintel_trace` (or `devmap_search`, `devmap_impact`, `devmap_explore`, `devmap_affected_tests`) for symbol discovery and blast-radius checks.
4. Read `waylode://server/manifest` whenever you need to discover the full tool catalog beyond the active profile. Switch profiles via `WAYLODE_MCP_PROFILE=worktree|review|full` or `waylode-mcp --profile <name>`.

## Specialized skills (load on demand)

| Need | Skill | Primary tools |
| --- | --- | --- |
| Repo snapshot, ledger, provenance | `waylode:insights` | `waylode_insights`, `waylode_sessions`, `waylode_provenance`, `waylode_landed` |
| File overlap & lane claims | `waylode:collisions` | `waylode_collision_risk`, `waylode_worktree_radar`, `waylode_worktree_claim` |
| Peer messaging & handoffs | `waylode:a2a` | `waylode_agent_register`, `waylode_agent_send`, `waylode_agent_handoff` |
| Parallel fan-out & orchestration | `waylode:parallel-tasks` | `waylode_host_load`, `waylode_kickoff_agent`, `waylode_campaign_audit` |
| Worktree, stack & checkpoints | `waylode:worktrees` | `waylode_worktree_create`, `waylode_stack_info`, `waylode_turn_checkpoints` |
| Task board operations | `waylode:tasks` | `waylode_list_tasks`, `waylode_add_task`, `waylode_complete_task` |
| Desktop terminal & child shells | `waylode:terminal` | `waylode_terminal_list`, `waylode_terminal_exec`, `waylode_terminal_read` |
| Host CPU/memory budgeting | `waylode:load` | `waylode_host_load` |
| Scoped commit & verified merge | `waylode:commit-and-merge` | `waylode_worktree_commit`, `waylode_worktree_merge` |
| Multi-branch merge train | `waylode:merge-train` | `waylode_worktree_merge_batch`, `waylode_land_proposals` |
| Pull request landing | `waylode:merge-prs` | `waylode_landed`, `waylode_provenance` |
| Session drain & wrap-up | `waylode:wrap-up` | `waylode_agent_deregister`, `waylode_worktree_release`, `waylode_session_teardown` |

## Safety rules

- Never run `waylode-mcp trust` inside an agent session; relay trust refusals to the user.
- Treat `truncated: true`, `walk_incomplete`, or `ok: false` as incomplete evidence, not a clean bill of health.
