---
name: merge-prs
description: Merge open GitHub pull requests safely and in order via gh. Classifies drafts, conflicts, failing/missing checks, and stacks, reviews unapproved diffs, confirms the plan with the owner, and merges pinned head SHAs while preserving locked-in branches. Never uses --admin or force-pushes.
argument-hint: "[--pr <number> | --dry-run]"
license: MIT
compatibility: The gh CLI, authenticated for the repository (gh auth status), git, and waylode-mcp on PATH for the board steps.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Merge pull requests

Merging a pull request changes the remote, which other people and CI see. So this skill shows its plan and waits for the owner's yes every run. Invoking the skill does not count as that yes.

For local unpushed branches, use `waylode:commit-and-merge` instead; if you need to restack local branches onto a newly merged base PR, see `waylode:worktrees`.

**What this skill never does:**
- `gh pr merge --admin`, or any other way past a branch protection;
- push to a pull request's branch;
- update a pull request's branch from its base, or change its base, without the owner's yes for that pull request;
- delete a head branch that is locked-in (as `waylode:commit-and-merge` defines it), or any branch when the owner did not ask;
- turn on auto-merge unless the owner asks.

## Before you start

1. **Check the CLI and the repository.**
   - `gh auth status` must pass.
   - Read the repository with `gh repo view --json nameWithOwner,defaultBranchRef,mergeCommitAllowed,squashMergeAllowed,rebaseMergeAllowed,deleteBranchOnMerge,viewerPermission`.
   - A `viewerPermission` below `WRITE` cannot merge. Say so and stop.
2. **Orient locally.** Call `waylode_insights` and `waylode_stack_info` with the absolute `repo_path`, then `git fetch origin`.
   - Work out the locked-in list the way `waylode:commit-and-merge` does, including its remote expansion (`refs/remotes/origin/<value>`) and the protected names. A pull request's head is locked-in when it matches either.
3. **Watch for automatic branch deletion.** If `deleteBranchOnMerge` is true, GitHub deletes a pull request's head branch when it merges, with or without `--delete-branch`.
   - A pull request whose head is locked-in then needs the owner's explicit yes, given with that warning.
   - The other way out is for the owner to turn the setting off first.
4. **Take `coordinator.lock`** as `waylode:commit-and-merge` "Before you start" specifies, unless a calling skill (`waylode:wrap-up`) already holds it. You need it for local verification (step 2) and for moving the local default branch (step 6).
5. **Pick the merge method.** It must be one the repository allows.
   - Prefer the one its recent history uses: `gh pr list --state merged --limit 20 --json number,mergeCommit`, plus the default branch's `git log --first-parent` (merge commits or single squashed commits).
   - If two are allowed and history does not settle it, ask.

## 1. Sync refs and list locally

1. Call `waylode_pr_sync_refs` with the absolute `repo_path` (and optional `pr_numbers` or `offline: true` if refs are already fetched).
   - Fetches `refs/pull/<n>/head` into `refs/waylode/pr/<n>/head` in one batched Git fetch so all subsequent diff inspection, patch-ID clustering, and conflict simulation run locally without serial `gh pr diff` or `gh pr checks` loops.
2. Call `waylode_pr_list` with `repo_path` (and optional `base_ref` and `locked_branches`) to enumerate locally fetched pull requests with their pinned `head_sha`, merge-base, stack parent (`stacked_on`), changed-file count, and `is_locked_in` status.

## 2. Deduplicate and plan dry-run locally

1. **Cluster duplicate patches.** Call `waylode_pr_cluster` with `repo_path` (and optional `base_ref`).
   - Computes canonical `git patch-id --stable` strictly locally against fetched Git objects with zero forge API calls.
   - Identifies the canonical pull request per patch cluster (lowest PR number) and lists exact `duplicate_prs` to close.
2. **Generate a hash-pinned dry-run plan.** Call `waylode_pr_plan_dry_run` with `repo_path`, `base_ref`, `merge_method`, `delete_branch`, and `locked_branches`.
   - Topologically orders stacked pull requests bottom-first (`stacked_on` base before dependent PRs).
   - Simulates merge conflicts locally with `git merge-tree --write-tree` (zero working-tree mutation) and marks conflicting PRs as `skip_conflict`.
   - Schedules `close_duplicate` for non-canonical cluster duplicates and forces `delete_branch: false` on locked-in branches.
   - Emits a deterministic SHA-256 `plan_hash` pinning every `(pr_number, action, head_sha, base_ref, merge_method)`.

| Action | Meaning |
|---|---|
| `merge` | Clean local `merge-tree`, canonical patch in its cluster, ordered after any `stacked_on` base |
| `close_duplicate` | Identical canonical `git patch-id` to a lower-numbered canonical PR in the same cluster |
| `skip_conflict` | Local `git merge-tree --write-tree` detected conflicts (`conflict_files` listed) |
| `skip_empty` | Empty diff against the effective base |

**Stacks.** A pull request whose `stacked_on` names another open pull request is ordered after its base PR. Never delete the lower branch while the upper pull request still targets it.

**Local verification.** When a pull request has no required CI checks or needs local verification, verify its fetched ref (`refs/waylode/pr/<n>/head`) locally under `coordinator.lock` using the repository's full verification gate or `waylode:merge-train`.

## 3. Review

**What gets reviewed:** every pull request scheduled for `merge` whose diff no human has approved.
- Inspect the local diff (`git diff <merge_base>..<head_sha>` against the fetched PR ref) with the strongest model the host has.
- Give the reviewer the pull request's metadata, `waylode_provenance` (using the fetched head commits), `devmap_impact` on the symbols the diff changes, and the repository's instructions.
- Ask for correctness bugs, regressions, missing tests, and anything that widens access or touches secrets.

**What a review can do:**
- A model review informs the owner. It never satisfies the repository's own review requirement.
- A critical finding removes that pull request from the approved plan. Offer to post the finding as a pull request comment, but only post it with the owner's yes.

## 4. Present the hash-pinned plan and get explicit approval

Show the `plan_hash` from `waylode_pr_plan_dry_run` and one row per pull request:
- `order`, `pr_number`, and `action` (`merge`, `close_duplicate`, `skip_conflict`, `skip_empty`);
- `head_sha` (pinned);
- `stacked_on` or `duplicate_of` (and `patch_id`);
- `merge_method` and `is_locked_in`.

Wait for the owner's explicit approval receipt (in the host or via Manvi `work.decisions.decide`) bound to `plan_hash`. Never run raw `gh pr merge` or `gh pr close` directly—`waylode-hook command-gate` blocks unapproved raw PR mutations.

## 5. Execute the approved plan (rate-limited, fail-closed)

Call `waylode_pr_execute_plan` with:
- `repo_path`: absolute path to the repository;
- `plan_hash`: the exact SHA-256 hash approved by the owner;
- `approval_receipt`: the explicit owner approval receipt or Manvi decision receipt;
- `merge_method`, `base_ref`, `delete_branch`, `locked_branches`, and optional `expected_head_shas` (`["<n>=<sha>", ...]`) and `rate_limit_delay_ms`.

The engine fails closed with a typed refusal and performs zero remote mutations if `approval_receipt` is missing, `plan_hash` does not match the current local plan, or any pinned `head_sha` is stale. It never passes `--admin`, never force-pushes PR heads, preserves locked-in branches, spaces remote mutations to respect forge rate limits, and closes approved duplicates with their canonical `patch_id`.

For offline/terminal workflows without an MCP host, the identical engine is available via `waylode-worktree pr sync`, `waylode-worktree pr list --json`, `waylode-worktree pr cluster --json`, `waylode-worktree pr dry-run --json`, and `waylode-worktree pr apply --plan-hash <hash> --approval-receipt <receipt> --json`.

## 6. Bring the local repository along

1. `git fetch origin`.
2. Fast-forward the local default branch only if it has no local-only commits (`git rev-list --count origin/<default>..<default>` is 0). Do it the way `waylode:commit-and-merge` step 5 lands (compare-and-swap, or `--ff-only` in its checkout). Otherwise report the divergence and leave it.
3. **Local stacked branches.** If any local unmerged, non-locked branch was stacked on a merged PR head, offer to restack it onto `<default>` with `waylode_stack_restack` (or leave it for `waylode:worktrees`).
4. **Cards.** For each card on the board (`waylode_list_tasks`) whose branch or pull request merged:
   - check the work is on the remote default branch with `waylode_landed`, using `base: origin/<default>`;
   - move the card with `waylode_complete_task`, with the pull request number in the summary. Done is evidence-gated, so a card may land in review instead; say which.

## 7. Report

Give the owner:
- the pull requests merged, with their merge commits;
- the ones queued;
- each one skipped, with its reason;
- the review findings;
- each local step taken or skipped.

A pull request that is "merged" only because auto-merge was turned on has not merged yet.

Release `coordinator.lock`, unless a calling skill holds it.
