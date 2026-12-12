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

## 1. Sync refs and cluster duplicates locally

1. **Fetch PR heads locally** without serial `gh pr diff` loops:
   - Run `waylode-worktree pr sync --repo <abs-path> --json` (or pass `--prs <n1,n2>` when scoping to specific pull requests). This fetches `refs/pull/<n>/head` into `refs/remotes/pr/<n>` locally.
2. **Cluster duplicate pull requests** using canonical `git patch-id`:
   - Call `waylode_pr_cluster` with `repo_path` (or run `waylode-worktree pr cluster --repo <abs-path> --json`).
   - Duplicate pull requests with identical canonical `patch_id` are grouped under the lowest `canonical_pr` number; flag duplicates for closure instead of reviewing or merging them twice.
3. **Read GitHub PR metadata** for draft, review, and check status:
   - Run `gh pr list --state open --limit 200 --json number,title,author,headRefName,headRefOid,baseRefName,isDraft,isCrossRepository,mergeable,mergeStateStatus,reviewDecision,labels,updatedAt`.
   - If 200 come back, there may be more. Say so, rather than presenting the list as complete.
   - `mergeable` can read `UNKNOWN` while GitHub computes it. Re-read that pull request after a few seconds, at most three times, and then report it as unknown.

## 2. Dry-run plan and classify

1. **Run the local quarantined dry-run planner:**
   - Call `waylode_pr_plan` with `repo_path` and `method` (`merge` | `squash` | `rebase`) — or run `waylode-worktree pr dry-run --repo <abs-path> --method <method> --json`.
   - The planner executes strictly locally inside an object quarantine (zero remote mutations, zero repo ODB writes) and reports:
     - canonical vs `skip_duplicate` pull requests;
     - `depends_on` / `blocks` stack dependencies and bottom-first merge ordering;
     - `conflict_with_base` and `conflict_in_sequence` with exact conflicting paths;
     - `locked_in` heads (`waylode.lockedBranch`, `archive/`, protected branches) that must never be deleted;
     - exact planned `gh pr merge` and `gh pr close` commands for owner review.
2. **Read required checks** for candidate ready pull requests:
   - Run `gh pr checks <n> --required --json name,state,bucket` and read the `bucket` of each row. With `--json` the command exits 0 even while checks are pending, so never judge by its exit status.
   - An empty list, or an error saying there are no required checks, means **no required checks**. In that case, read `gh pr checks <n> --json name,state,bucket` too, and report what ran.

Combine the local dry-run plan with GitHub metadata into these buckets (first match wins):

| Bucket | When |
|---|---|
| skip: duplicate | `waylode_pr_cluster` / `waylode_pr_plan` marks it `skip_duplicate` (identical canonical `git patch-id`) |
| skip: draft | `isDraft` |
| skip: not into the default branch | `baseRefName` is neither the default branch nor another open pull request's head (a stack) |
| skip: conflicts | `waylode_pr_plan` reports `conflict_with_base` or `conflict_in_sequence`, or `mergeable` is `CONFLICTING` (`mergeStateStatus` `DIRTY`) |
| skip: changes requested | `reviewDecision` is `CHANGES_REQUESTED` |
| checks failing | a required check's bucket is `fail` or `cancel` |
| checks pending | a required check's bucket is `pending` |
| no checks | no required checks: nothing has verified it |
| behind | `mergeStateStatus` is `BEHIND`: the base protection wants it up to date |
| blocked | `mergeStateStatus` is `BLOCKED` or `blocked_by_stack` in `waylode_pr_plan`. Name which rule or base PR blocks it. |
| needs review | no person has approved the diff (`reviewDecision` empty or `REVIEW_REQUIRED`), and nothing above applies |
| ready | `waylode_pr_plan` reports `ready`, `mergeStateStatus` is `CLEAN`, `HAS_HOOKS`, or `UNSTABLE`, every required check passes, and the diff is approved by a person or reviewed in step 3 |

**Only ready pull requests merge.** A "needs review" pull request becomes ready only if step 3 finds nothing critical, and GitHub itself does not block it.

**Stacks.** `waylode_pr_plan` orders stacks bottom-first via `depends_on` / `blocks`.
- Once the lower one has merged, the upper one's base must change to the default branch (`gh pr edit <n> --base <default>`). Ask before doing that.
- Never delete the lower branch while the upper pull request still targets it.

**No checks.** A pull request nothing has verified is not ready. Offer to verify it locally using its already-synced `refs/remotes/pr/<n>` ref:
1. Check that `refs/remotes/pr/<n>` equals the pull request's `headRefOid`. If it differs, re-run `waylode-worktree pr sync` and re-read the pull request.
2. Verify it as `waylode:commit-and-merge` step 4 does, with this skill holding `coordinator.lock`. That uses the repository's full gate, or `waylode:merge-train` for several pull requests.

## 3. Review

**What gets reviewed:** every canonical (non-duplicate) pull request in "needs review", and any ready one whose diff no person has approved.
- Inspect the local diff against its merge-base (`git diff <merge_base>..refs/remotes/pr/<n>`) with the strongest model the host has (in Claude Code, an `Agent` with `model: "opus"`; on Antigravity, Codex, Cursor, or OpenCode, the host's strongest review model or subagent).
- Give the reviewer the pull request's description, `waylode_provenance` (when the head commits exist locally), `devmap_impact` on the symbols the diff changes, and the repository's instructions.
- Ask for correctness bugs, regressions, missing tests, and anything that widens access or touches secrets.

**What a review can do:**
- A model review informs the owner. It never satisfies the repository's own review requirement.
- A critical finding moves that pull request to skip. Offer to post the finding as a pull request comment, but only post it with the owner's yes.

## 4. Plan, then get a yes (and approval receipt)

Present the `waylode_pr_plan` table — one row per pull request:
- number and title;
- bucket (and duplicate target / stack dependencies / conflict paths if any);
- the head sha to pin (`headRefOid` matching `refs/remotes/pr/<n>`);
- the method and exact planned `gh` command;
- the order;
- whether its head branch is locked-in.

**Order.** `waylode_pr_plan` orders stacks bottom-first and otherwise oldest ready pull request first. Wait for the owner's explicit yes, and take the plan as they edit it.

**Hook-enforced approval receipt.** `waylode-hook command-gate` fails closed on `gh pr merge` and `gh pr close` unless a matching, unexpired local approval receipt exists at `<git-common-dir>/waylode/pr-approvals/pr-<n>.json` with `{ "pr": <n>, "action": "merge" | "close", "head_sha": "<40-hex>", "approved_at_unix": <sec>, "expires_at_unix": <sec>, "approved_by": "<owner>" }`. Only proceed after the owner approves the plan and issues the matching receipt(s).

## 5. Execute approved `gh` commands, one at a time

For each pull request in the approved order:
1. **Re-read it** (`gh pr view <n> --json headRefOid,mergeable,mergeStateStatus,reviewDecision`).
   - Stop on that pull request if its head is no longer the pinned sha, or if it is no longer mergeable.
   - The earlier merges moved the base, so `BEHIND` and new conflicts show up here.
2. **Run the planned command** (guarded by `waylode-hook command-gate`):
   - Merge: `gh pr merge <n> --<method> --match-head-commit <pinned sha>`.
   - Duplicate close (only if approved by the owner): `gh pr close <n> --comment "Duplicate of #<canonical_pr> (canonical patch-id <short>)"`.
   - Add `--delete-branch` only if the owner asked for it and the head branch is not locked-in. That flag deletes the local branch as well as the remote one.
   - When `deleteBranchOnMerge` is on, the remote head is deleted anyway. Only merge a locked-in head after the owner's explicit yes from "Before you start".
   - In a merge queue, gh adds the pull request to the queue instead of merging it. Report it as queued, not merged.
3. **Read the result** with `gh pr view <n> --json state,mergeCommit`. Only `MERGED` with a merge commit counts.
4. **Next one.** If the next pull request is now behind, ask before `gh pr update-branch <n>`: it pushes a commit to that branch.
5. **Stacks.** After a lower pull request merges with its head branch deleted, GitHub may close or retarget the pull request stacked on it. Re-read the upper one before going on.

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
