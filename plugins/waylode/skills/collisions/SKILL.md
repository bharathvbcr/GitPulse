---
name: collisions
description: Detect overlapping uncommitted edits and semantic hazards across Waylode worktrees and agent sessions. Use before editing a file another worktree or session may hold, before merging or continuing a parked rebase, or when asked who is editing what.
argument-hint: "[<repo-relative-path>]"
license: MIT
compatibility: Requires waylode-mcp on PATH and an absolute git repository path.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Parallel worktrees and collisions

Coding agents isolate work under `<repo>/.<agent>/worktrees/<slug>`. Waylode labels those from directory layout (`claude`, `cursor`, `codex`, `gitpulse`, …). Git's own `.git/worktrees/` metadata is never labelled an agent session.

## Procedure

1. `waylode_insights` — count worktrees, live agent sessions (`agents.live`), and blocked operations.
2. `waylode_worktree_radar` — 3-layer parallel-agent radar combining pre-edit file/symbol intent claims (`claims.json`), 1-hop DevMap CSR call-graph semantic adjacency across dirty worktrees, and read-only quarantined `git merge-tree` checks across active branches.
3. `waylode_collision_risk` — files dirty in more than one worktree (`items`), and files dirty in a worktree two or more live sessions share (`shared_worktrees`). Two sessions in one checkout never show in `overlapping_files` because there is only one worktree.
4. Before starting edits in a parallel lane:
   - Declare intent with `waylode_worktree_claim` (`claimed_files`, `claimed_symbols`), or atomically pass claims to another agent via `waylode_claim_transfer`.
   - Measure local symbol/caller blast radius for pending changes with `waylode_codeintel_blast` (preserving `unattributed` and `walk_incomplete` honesty).
   - Check `waylode_worktree_inbox` for lane-level `interface_change` or handoff notices, and `waylode_agent_peek` / `waylode_inbox_read` for peer messages or structured asks (see `waylode:a2a` for the 4-channel decision matrix: use `waylode_worktree_send_message` for lane-scoped contract notices and `waylode_agent_send` for direct or broadcast peer coordination).
   - Inspect read-only facets directly via `waylode://radar{+repo_path}` and `waylode://blast{+repo_path}`.
   - Call `waylode_worktree_release` when done so stale claims do not block `waylode_worktree_prune`.
5. For each overlapping path, call `waylode_change_context` on each involved worktree before editing, and check `waylode_merge_conflicts` before merging.

If `unscanned_worktrees` is non-zero, the overlap list is incomplete. Do not treat it as "no collision".

The overlap list needs two dirty worktrees, so from a clean worktree it is empty even when another worktree holds the file you are about to edit. Before the first edit of a file, call `waylode_collision_risk` with `path` (repo-relative): it returns the row for that file, including a single other worktree holding it, plus scan coverage counts and `file_claims`. `ok: false` or `truncated: true` means a worktree was not read, and an empty `items` is then not evidence that nobody holds the file.

`file_claims` unify `file-claims.jsonl` and live `lanes/claims.json` entries (filtered for expiry, worktree existence, and PID/session liveness); declare claims with `waylode_worktree_claim` (there is no separate file-claim write tool). A declared claim comes from a card's planned files when a run starts (`source: declared`, `claimed by run <id>`) or a live lane claim (`run_id: "lane:<agent_id>"`). An observed claim is recorded by the edit hook when it lets a write through (`source: observed`, `holder: session <id>`). A dirty file in a shared worktree with no claim is owner unknown, not a collision with every session there. `claims_error` non-empty means the claim store was not read in full; `claims_truncated: true` means the list hit the 256-claim cap (`claims_total` gives the full count). When `shared_checkout_guard` is `Enforce`, the edit hook denies overlapping writes in a shared worktree held by another live session's active claim; in default `Ask` mode it surfaces a notice.

For landing, Waylode's `LandQueue` (`waylode_worktree_merge_batch`) uses a cross-process `mutation.lock` (`flock`), sorted-path SQLite WAL FIFO tickets (`land_tickets.sqlite`), and disjoint-dirty target advancement (`merge_tree::land`). See `waylode:commit-and-merge` and `waylode:worktrees`.

To see whether an agent that holds a file is stuck, call `waylode_watchdog_status`. It is a read-only check of registered peers, recorded heartbeats and the ledger's command rows, for stalls and for a command that fails again and again. Read each detector's `status`: `no_data` means it had nothing to judge, not that all is well; its `reason` counts agents it could not judge (in published builds stalls are judged for Claude Code agents only); and a finding is a reason to look, not permission to take the file over. When the agents seem to wait for each other instead, call `waylode_wait_graph` (see `waylode:a2a`).

If `sessions_ok` is false, some agent kind could not be observed (check each `agents.live.kinds` entry's `ok` field), so an empty `shared_worktrees` is not proof you are alone in your checkout.

A parked merge, rebase, cherry-pick, or revert (`operation_kind` on a worktree, or `operation` on change context) is blocked on a person. Do not push more edits into that worktree until it is continued or aborted in Waylode.

## When the MCP tools are not available

Run the same tools through `waylode-mcp` from the shell (see `waylode:insights` for exit statuses; exit 3 marks an incomplete scan):

```sh
waylode-mcp call waylode_collision_risk repo_path=/abs/repo path=src/lib.rs
waylode-mcp call waylode_worktree_radar repo_path=/abs/repo
waylode-mcp call waylode_active_changes repo_path=/abs/repo limit=50
waylode-mcp call waylode_worktree_claim --write --json - < claim.json
waylode-mcp call waylode_worktree_claim --write repo_path=/abs/repo agent_id=claude-1 branch=feat/x claimed_files='["src/lib.rs"]'
```
