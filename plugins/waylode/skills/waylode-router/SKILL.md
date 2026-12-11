---
name: waylode-router
description: Progressive MCP tool router for Waylode — start with the compact core toolset and load domain tools on demand via waylode_discover_tools to keep context lean across Claude Code, Codex, Cursor, Antigravity, VS Code, Windsurf, Zed, JetBrains, and Cline/Roo.
argument-hint: "[core | worktree | review | a2a | tasks | terminal | codeintel | host]"
license: MIT
compatibility: Requires waylode-mcp on PATH (with optional WAYLODE_MCP_PROGRESSIVE=1 or WAYLODE_MCP_PROFILE=core).
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode progressive tool router

When `waylode-mcp` runs in progressive discovery mode (`WAYLODE_MCP_PROGRESSIVE=1` or `WAYLODE_MCP_PROFILE=core`), the initial `tools/list` exposes a compact core toolset (< 15 tools) plus the `waylode_discover_tools` meta-tool.

## Start here

1. Use the core read-only tools already loaded (`waylode_insights`, `waylode_status`, `waylode_sessions`, `waylode_change_context`, `waylode_collision_risk`, `waylode_active_changes`, `waylode_host_load`, `waylode_codeintel_search`, `waylode_codeintel_impact`, `waylode_worktree_radar`) to inspect repository state.
2. When you need domain-specific tools, call `waylode_discover_tools` with a `domain`, `query`, or `profile` filter. By default `activate: true` registers the matching tools for the rest of the session and returns their input schemas plus the matching Waylode skill to consult.

## Domains available via `waylode_discover_tools`

| Domain | When to load | Companion skill |
| --- | --- | --- |
| `worktree` | Creating, switching, isolating, committing, merging, restacking, or pruning worktrees and turn checkpoints | `waylode:worktrees`, `waylode:commit-and-merge` |
| `a2a` | Peer agent registration, messaging, inbox waits, handoffs, and claim transfers | `waylode:a2a`, `waylode:collisions` |
| `tasks` | Listing, creating, importing, merging, or completing task board items | `waylode:tasks`, `waylode:parallel-tasks` |
| `review` | Provenance, landed-commit verification, merge conflict matrices, ledger verdicts, and campaign audits | `waylode:insights`, `waylode:merge-train` |
| `codeintel` | Full in-process DevMap graph queries (`dependencies`, `trace`, `dead_symbols`, `suspects`, `blast`, `devmap_*`) | `waylode:insights` |
| `terminal` | Spawning, reading, sending input to, or closing managed terminal/browser sessions and session teardown | `waylode:terminal`, `waylode:wrap-up` |
| `host` | Host load governance and macOS Keep Awake status/session control | `waylode:load` |

## Profiles

- `core` — compact default (< 15 tools) + `waylode_discover_tools`
- `worktree` — `core` + worktree/stack/checkpoint tools
- `review` — `core` + provenance/conflict/ledger/codeintel tools
- `full` — all canonical Waylode + embedded DevMap tools

Pass an absolute `repo_path` on every repository-scoped tool call.
