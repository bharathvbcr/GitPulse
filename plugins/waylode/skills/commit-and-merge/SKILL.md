---
name: commit-and-merge
description: Commit finished worktree changes by path, verify branches against the repository gate, and land them into the default branch via LandQueue while preserving locked-in branches. Never pushes, never deletes remote or locked-in branches, and never commits into live sessions.
argument-hint: "[--branch <name> | --dry-run]"
license: MIT
compatibility: git 2.43+ (merge-tree --write-tree, merge-file --object-id), waylode-mcp on PATH, a repository trusted in Waylode, and the repository's own gate toolchain.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Commit and merge

Commit what is finished, verify it, and merge it into the default branch. Locked-in branches are kept exactly as they are.

**What this skill never does:**
- push;
- delete, rename, reset, rebase or amend a remote branch or a locked-in branch;
- commit into a worktree that a live session holds;
- remove a worktree lock it did not create;
- kill a process.

The `waylode:wrap-up` skill runs this procedure as one of its steps. The `waylode:merge-prs` skill covers pull requests on the remote. The `waylode:worktrees` skill covers standalone branch, checkpoint, and stack operations.

Pass the absolute `repo_path` on every `waylode_*` and `devmap_*` call.

## Repository settings

Settings live in the repository's local git config (under the `gitpulse.*` compat namespace). Every worktree of the clone shares them, and none of them is committed.

| Key | Meaning | Default |
|---|---|---|
| `gitpulse.lockedBranch` | Multi-valued. Each value is a branch name or a pattern under `refs/heads/`, such as `labs`, `labs/**` or `release/2026-*` (matching below). | none |
| `gitpulse.gate` | The full gate command, run from the root of the worktree under test. | discovered (below) |
| `gitpulse.trainWorktree` | Path of the persistent integration worktree. A sibling path when the gate needs sibling checkouts beside it. | `<repo>/.worktrees/merge-train` |
| `gitpulse.gateDiskGb` | Free disk, in GiB, a full gate run needs. | 30 |

- Read them with `git config --get-all gitpulse.lockedBranch` and `git config --get gitpulse.gate`.
- This skill never writes them. When a setting is missing and you had to ask for it, show the owner the `git config --local …` line that would save it.
- **Before using the default integration worktree,** run `git check-ignore -q .worktrees/`. If `.worktrees/` is not ignored, add `/.worktrees/` to the clone's own exclude file, `$(git rev-parse --git-path info/exclude)`, which is never committed, and say that you did. Never put it under `.gitpulse/worktrees/`: that directory belongs to Waylode's lanes.

**The default branch.** Take the first of these that exists:
1. `git symbolic-ref --quiet --short refs/remotes/origin/HEAD`, without the `origin/` prefix;
2. `git config --get init.defaultBranch`;
3. `main`, then `master`.

Otherwise ask.

**The full gate.** Take the first of these that names one, and say which source you used:
1. `gitpulse.gate`.
2. The repository's own instructions (`AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`) naming the command that must pass before merging.
3. A local CI script: `package.json` `ci:local`, `ci` or `verify`; a `Makefile` or `justfile` `ci`, `verify` or `check` target; `./verify.sh`.
4. The steps the CI workflow runs for the default branch.

If none, or more than one, fits, ask the owner. Never invent a gate. Running the tests you guess are relevant is not running the gate.

## Locked-in branches

A branch is **locked-in** when any of these is true:

1. **Locked worktree.** `git worktree list --porcelain` shows a `locked` line in its worktree's block. The reason follows the word; `initializing` means Waylode is still creating it.
2. **Held by a live agent.** Any one of these makes it held:
   - `waylode_sessions` or `waylode_insights` (`agents.live`) lists a session in its worktree;
   - `waylode_worktree_radar` shows a lane claim on it;
   - an `in_progress` card on `waylode_list_tasks` names it;
   - `lsof -d cwd` shows a process whose working directory is inside its worktree. Agents' build and test children count.
3. **Protected name.**
   - The default branch, plus `main`, `master`, `develop`, `staging`, `production`, `trunk` and `release/**`.
   - Waylode's work-in-progress patterns: `wip/**`, `draft/**`, `**/wip` and `**/draft`.
   - `archive/**`.
4. **The repository's list:** every `gitpulse.lockedBranch` value.

**Expanding patterns.** Expand the protected names and the repository's values the same way, with git's own matching. Never hand-roll a glob.
1. Normalise each value first: drop a leading `refs/heads/` or `heads/`.
2. Expand it with:
   ```sh
   git for-each-ref --format='%(refname:short)' "refs/heads/<value>"
   ```
   Run it once per pattern. The matching rules:
   - `*` stays inside one path segment: `labs/*` matches `labs/geek` but **not** `labs/geek/v2`.
   - `**` crosses `/`: `labs/**` matches both, and `**/wip` matches `wip` at any depth.
   - A value with no wildcard matches that branch **and everything under `<value>/`**: `labs` matches `labs/geek` and `labs/geek/v2`.

   So write a whole family as `labs` or `labs/**`, never `labs/*`.
3. For remote branches (pull request heads), expand the same values under `refs/remotes/origin/<value>` after `git fetch origin`.

**A repository value that matches nothing** may be a typo, and then a branch the owner meant to keep has no protection. Report it, and delete nothing in this run until the owner answers. Merging may go on.

**Fail closed.** A facet that could not scan (`ok: false`, `truncated`, `deferred`) leaves the branches it covers as unknown, and an unknown branch is locked-in for this run.

**Recompute the list mechanically** at the start, again right before each merge, and again before each deletion. Intersect it with what you are about to touch, and refuse on any hit. A prose rule in a brief is not a check.

**What locked-in means:**
- **Never removed.** Never deleted, renamed, reset, rebased, amended or force-moved. Its worktree is never removed or pruned, and its lock is never removed.
- **Never committed into** by this skill. Its uncommitted work belongs to its holder.
- **Merged only when it verifies**, like any other branch. Merge it at the commit pinned when the plan was shown, never at a ref that may have moved since, and list it in its own group of the plan so the owner sees each one. Merging reads the branch and never changes it.
- **Held by a live agent:** merged only after its session has finished or gone idle, with its tip unchanged since the plan. Otherwise it is deferred to the next run, with the reason.

**Edge cases:**
- **Already merged.** Keep it, and don't call it stale.
- **Behind the default branch but not ahead.** There is nothing to merge; keep it.
- **A worktree on a detached HEAD with commits that are on no branch** (`git branch --contains <sha>` is empty). Treat it as locked-in and name its sha in the report. Never remove it.
- **A branch checked out in more than one worktree, or in the main checkout.** It is in use, so it is held.
- **A stale lock whose holder is gone.** It is still locked. Tell the owner; only they unlock it.
- **Branch names that start with `-` or contain unusual characters.** Pass full refs (`refs/heads/<name>`) and `--` before paths.

## Before you start

1. **Orient.** Call `waylode_insights`, `waylode_sessions`, `waylode_worktree_radar`, and `waylode_land_proposals` (`action: "list"`). Check each facet's `ok`: a facet that could not scan has not come back clean.
2. **Two-layer integration locking.**
   - **Layer 1 — Engine mutation lock (automatic):** Waylode's Rust engine (`waylode_worktree_merge` and `waylode_worktree_merge_batch`) automatically serializes ref and checkout mutations across processes via a kernel-released `flock` at `"$(git rev-parse --path-format=absolute --git-common-dir)/gitpulse/mutation.lock"`, and coordinates hot-file conflicts via sorted-path SQLite WAL FIFO tickets (`<common>/gitpulse/land_tickets.sqlite`). Never create a directory lock just to make a single `waylode_worktree_merge` call.
   - **Layer 2 — Coordinator run lock (multi-step gate/merge runs):** Multi-step workflows (`waylode:commit-and-merge`, `waylode:merge-train`, `waylode:merge-prs`, `waylode:wrap-up`) serialize the integration worktree and gate runs using an atomic lock directory at:
     ```sh
     COMMON="$(git rev-parse --path-format=absolute --git-common-dir)"
     LOCK_DIR="$COMMON/gitpulse/coordinator.lock"
     ```
     - **If a calling skill already holds `coordinator.lock`** (for example, `waylode:wrap-up` calling `commit-and-merge`, `merge-train`, or `merge-prs`), skip acquiring it and do **not** remove it on exit — the caller owns its lifetime.
     - **Otherwise acquire it atomically:**
       ```sh
       mkdir -p "$COMMON/gitpulse"
       if mkdir "$LOCK_DIR" 2>/dev/null; then
         printf 'pid=%s\nskill=commit-and-merge\nstarted=%s\n' "$$" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$LOCK_DIR/owner"
       fi
       ```
     - **If `mkdir` fails:** read `"$LOCK_DIR/owner"`.
       - If the recorded `pid` is alive (`kill -0 <pid>` succeeds) or matches a live peer in `waylode_agent_peers`, message that integrator (`waylode_agent_send`) and stop until they finish.
       - If `kill -0 <pid>` fails (or a legacy `merge-train.lock` directory is present with a dead PID), report the stale lock to the owner; never delete a lock you did not create without the owner's yes.
     - **Always release your own lock on every exit path** (`rm -f "$LOCK_DIR/owner" && rmdir "$LOCK_DIR"`).
   - **Look for an integrator operating outside the lock:**
     - entries in the default branch's reflog from the last few hours that this session did not make;
     - an integration branch (`train/*`, `integrat*`) whose tip moved in the last hour;
     - peers that `waylode_agent_peers` (or, in Claude Code, `ListAgents`) name as integrating.

     Message each one (`waylode_agent_send`) and agree on one integrator before doing anything.
3. **Check host load and disk.** Follow the `waylode:load` skill (`waylode_host_load`). Free disk must be at least `gitpulse.gateDiskGb`.
4. **Resolve.** Settle the default branch, the gate, and the locked-in list, as above. Also run `waylode_stack_info` so stacked branches are ordered bottom-up.

## 1. Inventory

For every local branch and every worktree, record:
- ahead and behind against the default branch (`git rev-list --left-right --count <default>...<branch>`);
- the age of its tip;
- its uncommitted file count;
- its locked-in reasons;
- the status of any card that names it (`waylode_list_tasks`);
- stack parent/children from `waylode_stack_info`;
- pending land proposals from `waylode_land_proposals` (`action: "list"`);
- whether its tip has landed: `waylode_landed` with `commit: <tip>` and `base: <default>` (recognises squash and rebase merges).

Put each branch in the **first** class that fits:

| Class | Meaning |
|---|---|
| integration | `train/*` and other branches a merge train or integrator built. They are never candidates. Keep the newest per integrator; the rest are listed for the owner. |
| unstarted | 0 ahead, and no commit was ever made on it: `git reflog show refs/heads/<branch>` has exactly one entry, its creation. Count the entries rather than reading the message: a branch made with `git update-ref` has an empty one. If there is no reflog at all, it is unknown: keep it. A lane that has not begun is never landed and never pruned. |
| landed | `waylode_landed` says `landed: true`, and the branch did carry commits of its own. Nothing to merge. |
| candidate | Ahead and not deferred. |
| deferred | A live holder is still working, it is `blocked` or `needs_input`, it conflicts (`waylode_merge_conflicts`), or it touches files a sibling lane holds (`waylode_collision_risk`). Record the reason. |

## 2. Commit

**Where you commit.** Only in a worktree that meets all of these:
- its branch is not locked-in, for any of the four reasons;
- no live session holds it;
- none of its changed files was modified in the last 15 minutes. A session the tools cannot see may still be writing.

**Everywhere else:**
- For a worktree a live session holds, ask that session to commit (`waylode_agent_send` or `waylode_worktree_send_message`) and wait for its reply. Never commit for it.
- For a dirty worktree whose session stopped mid-turn or is blocked, inspect `waylode_turn_checkpoints` to see the last checkpointed state, report the dirty files to the owner, and keep the branch deferred until the owner decides.
- For a worktree with recent changes and no visible holder, ask the owner.
- The default branch's own checkout: never commit there. The owner may name files to commit there, and then you commit only those, by path.

**In each worktree you commit in:**
1. Read `git status --porcelain=v1 -z` and the diff. Group the changes by concern: one coherent concern per commit.
2. Commit by explicit path using `waylode_worktree_commit` (`worktree_path`, `paths: [...]`, `message`, `allow_secrets: false`) — or `git add -- <paths>` + `git commit`.
   - Never pass `stage_all: true` (`git add -A`, `git add .`, or `git add -u`) on a worktree that may carry another session's or untracked files.
   - Never stage `.env*`, keys, credentials, or build output. Leave untracked files that look generated or secret where they are, and list them in the report.
3. Run the repository's quick checks for what changed (format, type check, the touched tests) before committing.
4. Write the message in the repository's own style (read `git log`): what changed and why.
5. Never switch branches in a worktree that still has uncommitted changes.

## 3. Plan, then get one yes

Show a table with one row per branch:
- branch (and stack parent if stacked);
- ahead and behind;
- class;
- locked-in reasons;
- the pinned commit (the tip sha now);
- any pending land proposal (`waylode_land_proposals`);
- the proposed order.

Order the candidates:
- a branch that contains or stacks on another goes after its parent (`waylode_stack_info`);
- otherwise the smallest and cleanest go first.

Locked-in candidates get their own group. Wait for the owner's yes, and take the plan as they edit it. Nothing merges without it.

## 4. Verify

- **Pre-check conflicts:** Run `waylode_merge_conflicts` across the candidate branches against the default branch, and confirm sequentially against what the integration branch holds now via `git merge-tree --write-tree --name-only --messages HEAD <sha>`. On a conflict, leave that branch out and record why. Never resolve conflicts in a branch you don't own.
- **Check provenance:** Call `waylode_provenance` on the candidate commits/paths to confirm who authored what and whether any file carries unexpected cross-lane attribution.
- **Gate the candidates:**
  - **Two or more:** run them through the `waylode:merge-train` skill with this batch. You already hold `coordinator.lock`, so `merge-train` skips acquiring/releasing it.
  - **One:** in the integration worktree, merge the pinned commit onto the default branch's tip with `git merge --no-ff --no-edit <sha>`. Then run the full gate there and compare it with a base run of the default branch, using merge-train's compare and confirm steps.
- **Review each candidate's diff** (`<merge-base>..<sha>`) with the strongest model the host has (in Claude Code, an `Agent` with `model: "opus"`; on other hosts, the strongest review model or subagent). Give the reviewer the brief, `waylode_provenance`, the branch's card if it has one, and `devmap_impact` on the symbols the diff changes. Ask for correctness bugs, regressions, and tests that would not fail without the change.
- **Record the verified result:** the commit, its tree (`git rev-parse <commit>^{tree}`), and any land proposal decision via `waylode_land_proposals` (`action: "decide"` with `candidate_tree_oid` and `verified_tree_oid`). Waylode's verification gate and `LandQueue` compare `^{tree}` equality and best-effort advance `refs/gitpulse/green/<default>` monotonically via CAS.
- **A branch that regresses** or fails review is not merged. Report its failing tests or findings (and `action: "drop"` its stale proposal if one existed). This skill never deletes the branch; `waylode:wrap-up` decides that.

## 5. Land

Choose the Waylode landing tool matching your batch size — both default to preserving worktrees (`remove_worktree(s): false`) and refuse to delete locked or `archive/**` branches while saving backup refs under `refs/gitpulse/backups/<branch>-<ts>` (pruned asynchronously off the merge hot path by scheduled repository hygiene under `prune_internal_refs`: default/minimum 7-day retention, 50 backup refs per repository, and 20 conflict proposals per branch hash under `refs/gitpulse/proposals/*`):

1. **Multi-branch batch (2+ candidates) — `waylode_worktree_merge_batch` (`LandQueue`):**
   - Pass `lanes: [{ branch, worktree_path?, source_oid: <pinned sha>, squash: false, commit_message?, hot_files?, verify_in_scratch? }]`, `target_branch: <default>`, and `remove_worktrees: false`. `verify_in_scratch: true` checks the combined candidate out in a scratch worktree and runs the repository's CI steps there before landing: a failure, or a repository with no CI steps, refuses the landing, and a pass advances `refs/gitpulse/green/<target>` (read each lane's `green_ref_note`, which also names a cold-scratch fallback). The check takes as long as the repository's gate, so run your own gate first and use it when you want the landing recorded as verified.
   - `LandQueue` coalesces the batch into one `ObjectQuarantine` + one `git pack-objects` migration + one atomic CAS `update-ref`, isolating conflicting lanes without losing clean lanes (`CompleteEarly` safety proof, `split_dependents`, and sequential solo fallback on hook rejection).
   - Inspect `landed_count`, `failed_count`, and per-lane `outcomes` (`landed`, `already_landed`, `conflict`, `held`, `failed`).
2. **Single branch — `waylode_worktree_merge`:**
   - Pass `branch`, `target_branch: <default>`, `squash: false`, and `remove_worktree: false` (keeps the worktree and branch intact until Step 6 verifies and backs up).
   - Guards `gitpulse.lockedBranch` and `archive/**` automatically and writes a backup ref (`refs/gitpulse/backups/<branch>-<ts>`) before any destructive ref move; expired or over-cap backup refs are reclaimed during scheduled or manual hygiene sweeps (`prune_internal_refs`, 7-day TTL, 50 per repository) rather than on the merge write path.
   - Both tools serialize under `<common>/gitpulse/mutation.lock` (`flock`), record `land_identities` (`(target_ref, source_oid) -> landed_oid`, `revertOf`-aware) in `.devcouncil/ledger.sqlite`, and advance checkouts holding `<default>` via `git read-tree -m -u` while preserving strictly disjoint uncommitted edits and failing closed on all 5 data-loss guards (APFS case-folding, existing/ignored destination paths, `160000` gitlinks, untruncated dirty scan, per-holder `index.lock`/repo-op checks, and `pre_cached_digest` rollback).
3. **Restack remaining stacked children (optional, non-locked only):**
   - If a lower branch in a stack landed and an unmerged, non-locked child branch was stacked on it (`waylode_stack_info`), ask the owner before calling `waylode_stack_restack` (`branch`, `onto: <default>`, `fork_point: <old parent tip>`) so the upper branch replays cleanly onto the new default tip without rewriting locked branches.
4. **If `waylode_worktree_merge` / `waylode_worktree_merge_batch` is unavailable or `refs/heads/<default>` moved since verification:**
   - Re-verify if `git rev-parse <new>^{tree}` differs from the verified tree.
   - Manual fallback without `LandQueue`:
     - **Checked out nowhere:** `git update-ref refs/heads/<default> <new> <old>`.
     - **Checked out in a clean or strictly disjoint-dirty worktree:** `git merge --ff-only <new>` in that worktree.
5. **If git or `merge_tree::land` refuses** because dirty files overlap the landing (`HeldReason::CheckoutDirty`), stop. Show the owner the overlapping paths and whose session holds them. Land only after the holder commits, or after the owner explicitly approves an emergency manual three-way landing.

   **Emergency / Manual Fallback Only — Three-way landing (`git merge-file`):** Use *only* when `waylode_worktree_merge` / `LandQueue` refuses an overlapping dirty file and the owner explicitly approves merging uncommitted edits in place. Run in the `<default>` checkout from tip `<old>`, passing `--literal-pathspecs` everywhere:
   1. List dirty paths (`git status --porcelain=v1 -z -uall --no-renames`) and landed paths (`git diff --no-renames --raw -z <old> <new>`).
   2. Refuse unless every overlap is a regular file modified on both sides with nothing staged (`git diff --cached --no-renames --name-only -z`), no type/mode/symlink/submodule (`120000`/`160000`) change, no existing/ignored file at a newly added path (`test -e <path> || test -L <path>`), and no file/directory prefix collision.
   3. Save every dirty file as a blob (`git hash-object -w -- <path>`).
   4. Merge each overlap into a temp file (never in place): `git merge-file -p --object-id <saved blob> <old>:<path> <new>:<path> > <tmp>`. Non-zero exit = conflict: delete temps and stop.
   5. Re-verify each overlapping file still hashes to its saved blob, write `cat <tmp> > <path>` (preserving mode), and remove `<tmp>`.
   6. Write remaining landed paths via `git --literal-pathspecs restore --source=<new> --worktree -- <paths>`.
   7. Move the ref last by CAS (`git update-ref refs/heads/<default> <new> <old>`). If CAS fails, restore merged files from saved blobs, clean newly added paths (`git --literal-pathspecs clean -f -- <added>`), restore the rest from `<old>`, and stop.
   8. Align the index (`git --literal-pathspecs reset -q -- <landed paths>`) and verify every untouched dirty file still matches its saved blob.

   This requires the owner's explicit yes every time.
6. **Never push.** Say that the default branch moved locally, and by how many commits.

## 6. Tidy what this run merged

Recompute the locked-in list first. Then, for each branch merged in this run that is **not** locked-in:
1. Confirm with `waylode_landed` that its tip is on the default branch.
2. Take a create-only backup ref: `git update-ref refs/backup/<yyyymmdd-hhmm>/<branch> <sha> ""`. The empty old value makes it fail rather than overwrite an existing ref.
3. **If it has a worktree,** call `waylode_worktree_prune` with `branch`: first with `dry_run: true`, then without it. Read each worktree's own outcome in `outcomes`.
   - The tool skips a worktree with a live process, a lane claim or a live session, and those stay.
   - Never pass `force`. It also discards uncommitted files.
   - If the tool skips a clean worktree only because of its own integration check (a squash or rebase landing that `waylode_landed` recognised), `git worktree remove <path>` without `--force` is the fallback. It refuses a dirty or locked worktree.
4. **If no worktree is left,** delete the branch with `git update-ref -d refs/heads/<branch> <backed-up sha>`. Check first that `git worktree list --porcelain` has no `branch refs/heads/<branch>` line: `update-ref -d` does not look, and deleting a checked-out branch leaves that worktree on an unborn branch. That is a compare-and-swap, so it fails if the branch moved. Do not use `git branch -d`: it checks the branch's upstream rather than the default branch, and refuses squash-landed work.

Locked-in branches stay, merged or not.

## 7. Report

Write `commit-and-merge-<stamp>.md` to `"$(git rev-parse --path-format=absolute --git-common-dir)/gitpulse/reports/"`. Never write it into a tracked path of the main checkout. It holds:
- the commits made, with their worktrees;
- the plan as approved;
- what merged (and whether via `waylode_worktree_merge_batch` or `waylode_worktree_merge`), with the default branch's old and new tip;
- any stacked branches restacked via `waylode_stack_restack`;
- what was deferred or left out, and why;
- the locked-in branches, each with its reason;
- the backups and deletions;
- each check that was not run, and why.

Release `coordinator.lock` (unless a calling skill holds it), and tell the owner the same in a few lines.
