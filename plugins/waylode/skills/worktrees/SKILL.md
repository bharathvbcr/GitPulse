---
name: worktrees
description: Manage Waylode worktree and branch lifecycles over MCP — create isolated zero-copy or sparse worktrees, switch or isolate dirty checkouts, sync DevMap overlays, make scoped secret-gated commits, inspect and restack branch stacks, inspect or restore turn checkpoints and op snapshots, review merge conflict matrices and land proposals, audit campaigns, and prune safely.
argument-hint: "[create | switch | isolate | commit | stack | restore | prune]"
license: MIT
compatibility: Requires git 2.43+, waylode-mcp on PATH, and a repository trusted in Waylode for write operations.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode worktree and branch lifecycle

Use Waylode's worktree tools instead of raw `git worktree` / `git rebase` plumbing so every lane gets copy-on-write dependency caches, zero-copy DevMap overlays, claim tracking, pre-operation undo snapshots, and policy guards. Pass the absolute `repo_path` on every `waylode_*` call.

## Tool overview

| Tool | Kind | Purpose |
| --- | --- | --- |
| `waylode_launch_preflight` | read | Check a planned launch against dirty checkouts, active claims and symbol/blast-radius hazards without changing anything |
| `waylode_plan_wave_batch` | read | Compute deterministic conflict-free wave batches for up to 20 candidate tasks using file/symbol overlap and DevMap 1-hop CSR hazards |
| `waylode_worktree_create` | write | Create an isolated lane worktree with an optional launch preflight, CoW caches, zero-copy DevMap base pointer, and sparse cones |
| `waylode_worktree_switch` | write | Switch a clean worktree to another branch safely |
| `waylode_worktree_isolate` | write | Move dirty edits out of a shared/main checkout into a new dedicated worktree |
| `waylode_worktree_overlay_sync` | write | Compile/sync a zero-copy lane's DevMap delta overlay against its working tree |
| `waylode_worktree_commit` | write | Scoped, secret-gated commit inside a worktree without shelling out to raw git |
| `waylode_worktree_prune` | write, destructive | 6-point verified worktree removal (`dry_run: true` first; honours locks, claims, and live sessions) |
| `waylode_turn_checkpoints` | read | List per-turn worktree snapshots or read a bounded patch by `id` |
| `waylode_checkpoint_restore` | write, destructive | Restore a worktree from a turn checkpoint or list pre-op git snapshots |
| `waylode_merge_conflicts` | read | Pairwise ODB-quarantined merge-conflict matrix across all worktrees |
| `waylode_provenance` | read | Verification freshness (`verified`, `confidence`, `verification.verdict`) and base relation |
| `waylode_stack_info` | read | Inspect branch stack parent/child topology and ahead/behind counts |
| `waylode_stack_restack` | proposal | What restacking a branch onto a new base would move and leave; changes nothing |
| `waylode_land_proposals` | write | List, inspect, decide, drop or land ODB conflict-resolution land proposals |
| `waylode_resolve_conflicts` | write | Preview, then apply, what fixed rules make of the conflicts in a checkout |
| `waylode_campaign_audit` | read | Audit multi-lane campaign integrity, convergence, and stalled lanes |
| `waylode_campaign_list` | read | List persisted Campaign DAGs and their aggregate status |
| `waylode_campaign_status` | read | Inspect a Campaign DAG's topology, per-node status, and commits |
| `waylode_campaign_create` | write | Validate and persist a new Campaign DAG (execution remains human-consented) |
| `waylode_campaign_cancel` | write, destructive | Cancel a Campaign DAG that no process is running or landing; it cannot be resumed or landed after |

## 1. Create, isolate, and switch worktrees

- **New lane (`waylode_worktree_create`):**
  - Pass `repo_path`, `branch`, and `candidate_files` (plus optional `candidate_symbols` / `task_id`) so the lane is checked against active claims and dirty checkouts first. The finding is advice in `preflight` (`state`: `not_checked`, `clear`, `warning`); with `require_preflight: true` a finding refuses and creates nothing, and `force: true` with `override_reason` overrides it and is recorded. Also accepts optional `base_ref`, `layout` (`"nested"` under `.gitpulse/worktrees/<slug>` or `"sibling"` beside the repo — both are supported by `waylode_terminal_spawn` `cwd`), `share_cache: true` (CoW `target/`, `node_modules/`, `.venv`), `zero_copy: true` (lightweight `<512 B` DevMap base pointer + Blake3/CAS delta overlay), and `sparse_paths` (DevMap-guided `--cone` checkout).
  - After creating a lane, declare its file/symbol footprint with `waylode_worktree_claim` (see `waylode:collisions`).
  - On git 2.48+ creating a worktree sets `extensions.relativeWorktrees` on the repository. It stays after the worktree is removed, and git older than 2.48 then refuses to open the repository; tell the user if they rely on an older git there.
- **Isolate dirty edits (`waylode_worktree_isolate`):**
  - When uncommitted changes accidentally accumulated on `main` or a shared checkout, use `waylode_worktree_isolate` to move them cleanly into a dedicated branch/worktree instead of stashing across shared sessions.
- **Switch branch (`waylode_worktree_switch`):**
  - Switches a clean worktree to another branch through the policy gate; refuses dirty checkouts rather than discarding work.
- **Sync DevMap overlay (`waylode_worktree_overlay_sync`):**
  - Refreshes the lane's stacked DevMap delta overlay after edits or rebases so `devmap_impact` and `waylode_worktree_radar` see current symbols.

## 2. Scoped commits (`waylode_worktree_commit`)

Prefer `waylode_worktree_commit` over raw `git add`/`git commit`:

- Pass `repo_path`, optional `worktree_path`, `message`, and explicit `paths: [...]` (avoid `stage_all: true` in shared checkouts where untracked or sibling edits may exist).
- Leave `allow_secrets` unset/`false`: commits are secret-scanned by default and fail closed on detected credentials (passing `allow_secrets: true` over MCP fails closed with `secret_override_refused`; secret overrides are human-only).
- Use `amend: true` only on unpushed local commits you own and never on a locked-in branch.
- Returns `commit_sha`, `staged_paths`, and `output`.

## 3. Turn checkpoints and pre-op snapshots

1. **Inspect checkpoints (`waylode_turn_checkpoints`):**
   - Read-only. Lists captured turn snapshots for a worktree (or pass `id` for a bounded patch). If `omissions.untracked_omitted > 0`, the snapshot is partial — report that before restoring.
2. **Restore or list (`waylode_checkpoint_restore`, destructive):**
   - **List pre-op git snapshots:** call with `list_op_snapshots: true` to inspect available `refs/gitpulse/ops/*` snapshots.
   - **Undoing a whole operation is left to a person.** `op_snapshot_ref` is refused, with or without `force`: it would move every branch and tag back and delete the ones made since. Tell the user which snapshot you mean; they undo it in the Waylode app under Graph › HEAD moves › Agent ops.
   - **Restore a turn checkpoint:** pass `checkpoint_ref` and `worktree_path`. Never pass `force: true` without telling the user what dirty edits will be overwritten and getting their confirmation.

## 4. Branch stacks and restacking

When working on stacked feature branches (e.g., `feat/part-2` built on `feat/part-1`):

1. Inspect the hierarchy with `waylode_stack_info` (`repo_path`, optional `branch`). Check `truncated` before assuming the full graph is shown.
2. When a lower branch is squashed, amended, or landed onto the default branch, ask `waylode_stack_restack` what restacking the upper branch would do:
   - Pass `repo_path`, `branch`, `onto` (the new base branch/OID), and optional `fork_point` (the old tip of the lower branch before it was squashed — equivalent to `git rebase --onto`).
   - It changes nothing. Show the owner `would_move` (everything stacked above `branch` is in it), `left_out` and `warnings` (commits that would not be copied, signatures that would be lost); an error is the reason it would be refused, such as a branch that is already pushed or a Git older than 2.53. To run it, the owner opens the Stack view, presses "Restack onto…" and pastes the line in `proposal`; the Restack button on a branch does not take it over. Do not rebase the stack yourself instead, nor after a refusal: that is the owner's decision. Re-run tests after restacking.

## 5. Pre-merge diagnostics, proposals, and campaign audits

- **Pairwise conflict check (`waylode_merge_conflicts`):** run before planning a batch merge. Read-only ODB-quarantined check: `items` lists each worktree pair that is `conflict` (with exact paths) or `unknown`, and `clean` counts the others (`ok: false` + `truncated` above 8128 pairs means counts are a floor, and a pair that is not listed may be unchecked).
- **Verification provenance (`waylode_provenance`):** check whether a branch tip already carries a full-suite passing note (`verified: true`, non-null `confidence`) and how it sits relative to base (`landed_on_base`, `ahead`, `behind`). Rewrites invalidate prior verification notes.
- **Land proposals (`waylode_land_proposals`):** manage ODB conflict-resolution proposals generated during landing:
  - `action: "list"` — enumerate active proposals (`proposals`, `total`, `malformed_refs`).
  - `action: "read"` — inspect one proposal (`branch` / `ref_name`, optional `include_blobs: true`).
  - `action: "decide"` — record a verified resolution decision (`candidate_tree_oid`, `verified_tree_oid`, `origin: "human" | "model" | "cache"`, `held`, `policy_allows_auto_land`).
  - `action: "drop"` — discard a superseded or rejected proposal.
- **Conflicts in a checkout (`waylode_resolve_conflicts`):** call it without `apply` first and read each file's `tier` or `reason`, then with `apply: true` and, as `expected_revisions`, one `{"file_path":"src.rs","revision":"…"}` for every file the preview shows as `resolved`; one that is missing stops the whole apply. For a single file, pass its `file_path` both times. Read every file it settled before you commit. What it leaves is yours to resolve. Where Manvi is installed it refuses `apply: true`; the preview still says what the rules make of each file, and the person can settle it in the app. `waylode_worktree_merge` follows the person's own setting for this, off by default; when its result has `auto_resolved` files, read those too. The merge commit names them in `Waylode-Settled-By-Rule` trailers. Such a merge runs the repository's CI steps first and merges nothing when they fail or there are none; that can outlast the call, so read the target branch before you retry.
- **Campaign audit (`waylode_campaign_audit`):** read-only health check across all active lanes, claims, and convergence signals before landing or wrapping up.

## 6. Safe pruning (`waylode_worktree_prune`)

1. Release any lane claim you hold first with `waylode_worktree_release` (an active claim blocks pruning).
2. Always run `waylode_worktree_prune` with `dry_run: true` first, then without `dry_run` after checking every row in `outcomes`.
3. Never pass `force: true` unless the owner explicitly approved discarding uncommitted files. `force` also goes ahead without the repository's `pre_remove` hook when that hook failed or may not run. Locked worktrees, `gitpulse.lockedBranch` entries, `archive/**`, and live sessions are always protected.
4. For merging verified branches into the default branch, use `waylode:commit-and-merge`; for full multi-agent teardown and cleanup, use `waylode:wrap-up`.
