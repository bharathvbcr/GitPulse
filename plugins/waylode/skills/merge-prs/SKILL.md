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

## 1. Sync & List (via `manvi serve`)

Sync the open pull request backlog and fetch PR head refs locally into `refs/remotes/pr/<n>` using the `manvi serve` PR daemon:
- Via MCP: `waylode_pr_sync` (with `repo_path`, `limit: 200`, `fetch_refs: true`), then `waylode_pr_list`.
- Via CLI: `waylode-worktree --json pr sync --repo <repo_path> --limit 200` and `waylode-worktree --json pr list --repo <repo_path>`.
- Via Manvi native tools: `devcouncil_pr_sync` and `devcouncil_pr_list`.

The daemon persists the synced backlog snapshot on disk so long-lived PR campaigns survive across sessions and restarts. If 200 pull requests return, say so rather than presenting the list as complete.

## 2. Cluster & Sort (local Git objects, zero cloud relay)

Run local canonical `git patch-id --stable` clustering in `manvi serve` to detect exact duplicate PRs and file overlap without making additional remote calls:
- Via MCP: `waylode_pr_cluster` (with `repo_path`, `base_ref: <default>`).
- Via CLI: `waylode-worktree --json pr cluster --repo <repo_path> --base <default>`.
- Via Manvi native tools: `devcouncil_pr_cluster`.

Cluster results persist in `manvi serve` and identify canonical PRs vs. duplicate PRs. For required status checks on candidate PRs, inspect `gh pr checks <n> --required --json name,state,bucket` when needed, and verify each PR's bucket (`skip:draft`, `skip:conflicts`, `skip:changes_requested`, `behind`, `blocked`, `needs_review`, `ready`).

**Only ready pull requests merge.** A `needs_review` pull request becomes ready only if step 3 finds nothing critical and GitHub's branch protection allows it.

**Stacks.** A pull request whose base is another open pull request's head merges after that one. Never delete the lower branch while the upper pull request still targets it.

## 3. Review

**What gets reviewed:** every pull request in `needs_review`, and any ready one whose diff no person has approved.
- Review the local PR diff (`refs/remotes/pr/<n>`) with the strongest model the host has.
- Give the reviewer the pull request's description, `waylode_provenance`, `devmap_impact` on the symbols the diff changes, and the repository's instructions.
- Ask for correctness bugs, regressions, missing tests, and anything that widens access or touches secrets.

**What a review can do:**
- A model review informs the owner. It never satisfies the repository's own review requirement.
- A critical finding moves that pull request to skip. Offer to post the finding as a pull request comment, but only post it with the owner's yes.

## 4. Dry-Run Plan & Durable Approval (`work.decisions.*`)

Submit the dry-run plan to `manvi serve`:
- Via MCP: `waylode_pr_plan` (with `repo_path`, `base_ref`, `method`).
- Via CLI: `waylode-worktree --json pr plan --repo <repo_path> --base <default> --method <merge|squash|rebase>`.
- Via Manvi native tools: `devcouncil_pr_plan`.

`manvi serve` runs local `git merge-tree --write-tree` dry-run checks on every planned merge, pins each PR's exact `head_sha`, computes a deterministic SHA-256 `plan_digest`, and creates a durable pending `work.decisions.*` approval record (`decision_id`, `decision_payload_digest`) that survives restarts.

Show the owner one row per planned action:
- number and title;
- action (`merge` or `close` duplicate) and bucket;
- pinned `head_sha` and local `dry_run_ok` status;
- `plan_id`, `plan_digest`, and `decision_id`;
- whether its head branch is locked-in.

**Wait for owner approval.** Do not call `pr.execute` until the owner approves the linked `work.decisions.*` record (`work.decisions.decide` with `decision: "approve"`). `manvi serve` refuses any unapproved `pr.execute` with `E_PR_APPROVAL_REQUIRED` and makes zero remote forge calls.

## 5. Rate-Limited Execution & Status Polling

Once the owner approves the `work.decisions.*` record, start or resume execution in `manvi serve`:
- Via MCP: `waylode_pr_execute` (`repo_path`, `plan_id`, `plan_digest`, `decision_id`), then poll `waylode_pr_status`.
- Via CLI: `waylode-worktree --json pr execute --repo <repo_path> --plan-id <id> --plan-digest <sha256> --decision-id <id>`, then poll `waylode-worktree --json pr status --repo <repo_path> --job-id <id>`.
- Via Manvi native tools: `devcouncil_pr_execute` and `devcouncil_pr_status`.

`manvi serve` runs mutations in a bounded background worker:
1. Re-checks each PR's live remote head SHA against the pinned `head_sha` before every mutation (skipping any PR whose head moved).
2. Merges with `--match-head-commit <pinned_sha>` (never `--admin`, never force-push) or closes exact duplicates with an auditable reason.
3. Pauses cleanly on GitHub rate-limit responses (`state: "rate_limited"`, `resume_after`) and resumes automatically without manual retries, persisting per-PR progress across restarts.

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
