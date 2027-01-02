# Work: parity with the Svelte view

What `waylode-gpui-work` does of `WorkView.svelte`, `dashboard/`,
`WorktreesPanel.svelte`, `ConflictEditor.svelte`, `CodeStackViewer.svelte`,
`campaigns/`, `BranchTagCleanup.svelte`, `TurnCheckpointsPanel.svelte`, the
provenance badge, and the files they import. The Svelte app still ships; nothing
here replaces it yet.

**The host adapter is pending.** There is no `waylode.rs`. `WorkBackend` has one
method per `cmd_*` the Svelte views call, and only the in-memory backend
(`Scripted`) implements it. The views have been driven by tests, never against a
real repository, and never looked at on a screen.

States: **ported** works as in Svelte apart from the differences listed below,
**partly** lacks what is named, **missing** is not there and has no control.

`WorkView` holds seven tabs: Dashboard, Worktrees, Conflicts, Branch chains,
Campaigns, Turn checkpoints, Cleanup. Each can also be used alone.

## Dashboard

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `WorkView.svelte`: open repository, its branch, upstream, files, parked operation | partly | The policy verdict beside a mutation is a note in words, without the badge and its details. |
| `WorkView.svelte`: collisions, shared worktrees | ported | |
| `WorkView.svelte`: work in flight: tiles, filter, facets, rows | partly | At most 50 links of a kind in a row, and it says so. No hover card on a pull request. |
| `WorkView.svelte`: disclosures for branch chains and cleanup, conflict editor in the page | ported | They are tabs, not parts that fold open. |
| `WorkView.svelte`: "Remotes, submodules and stash" | missing | `RepoPanel.svelte` is not part of this crate; remotes and stash are in `branches`. |
| `WorkView.svelte`: policy activity | missing | `PolicyActivity.svelte` is not part of this crate. |
| `WorkView.svelte`: jump to a part with a flash, from the command palette | missing | The host can call `WorkView::open`. Nothing flashes. |
| `GitHubCards.svelte`, `DashboardCard.svelte`, `DashboardRow.svelte`, `SegmentBar.svelte`, `DeadlineStrip.svelte` | ported | Cards wrap in one row of a fixed minimum width instead of a container query. |
| `TasksCard.svelte` | ported | |
| `AgentsCard.svelte` | partly | The host supplies the agents (`agents_now`, `set_agents`). One icon for every launcher. |
| `BranchesCard.svelte` | partly | A branch opens its newest commit. Svelte filters the graph to the branch, for which the kit has no destination. |
| `work/projection.ts`, `work/focus.ts`, `work/load.ts`, `work/dashboard.ts`, `work/dashboardTasks.ts` | ported | `work/contracts.ts` is replaced by typed decoding. |
| Feature switches | partly | The host hides cards with `set_hidden`. |

## Worktrees and landing

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `WorktreesPanel.svelte`: list, status, divergence, disk, routes, task, pull request | ported | No hover card on a pull request. |
| Create: new or existing branch, start point, sparse paths, caches, code map, hooks with approval | ported | |
| Create: suggest a branch name | partly | Offered when the host names a ready model (`set_ai`). Asking for consent to a new model server is the host's; until then the refusal is shown. |
| Open, lock, unlock, move, say where it was moved to, prune, repair, sync build cache, bind a task, AI summary | ported | The tabs, pins and drafts of a folder that moved follow through `WorktreeEvent::Moved`, which the host must act on. |
| Remove, discard changes, merge and remove | ported | The second press runs it, as in Svelte. One row is armed at a time. |
| Fork | partly | The worktree is forked. Its saved Claude conversation is not forked into a hosted terminal. |
| Restack after landing (`PostLandRestackSteps.svelte`, `workbench/postLandRestack.ts`) | ported | |
| Landing queue and its recovery (`SettledFiles.svelte`, `workbench/landQueueWatch.ts`) | partly | Progress is pushed by the host with `train_event`. |
| Review queue with keys | ported | The place in the queue is kept by the view, not across restarts. |
| Claims of files | missing | The Svelte work views show none either; claims and their transfer are in the agents' inbox, which is another surface. Collisions are in the dashboard. |
| "Show tab" for a worktree that is already open | missing | The button always says "Open". |
| Trust question for an untrusted folder | missing | The host must ask. |

## Conflicts

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `ConflictEditor.svelte`: files, filter, blocks, accept ours, theirs, both, base, custom text, undo, redo, reset, bulk choices | ported | One virtual list replaces the pages of blocks. Pickers are menus and segments. |
| Word comparison (`ConflictComparison.svelte`) | partly | One grid instead of two panes that scroll together. No syntax colours. |
| Result preview, whole file choices, staged review, external tool | partly | The result stands beside the conflicts from 1350 px on. Lines over 4000 characters are cut on screen and marked. |
| Edit the whole file as text | partly | Up to 1 MiB. |
| Retained drafts and recovery copies | ported | Text cannot be selected in the view, so each has a Copy button. |
| Resolve automatically, with preview | ported | |
| Proposals without a working tree, and landing them | ported | They are a tab of the conflicts. |
| `OperationBanner.svelte`: continue, skip, abort | ported | |

## Branch chains, campaigns, checkpoints, cleanup, provenance

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `CodeStackViewer.svelte`: tree, checkout, restack with plan, sync, create and update pull requests | partly | After a policy refusal the links that explain it (`compareRef`, `explainRefusal`) are missing. The commits of a clean lane are shown in the view. |
| `CampaignsMatrixPanel.svelte`: campaigns, steps, races, comparison, consent, promotion, retired lanes | ported | |
| `TurnCheckpointsPanel.svelte`, `diff/turnCheckpoints.ts` | partly | The patch has no syntax colours. Counts that were cut say "at least". Settings of the capture beyond turning it on are in the settings. |
| `BranchTagCleanup.svelte` | partly | "Stale branches..." is missing: that dialog is in `branches`. |
| `repos/branchUndo.ts` | ported | Undo is a button in the view, since kit toasts carry no action. It lasts as long as the view. |
| `provenance/badge.ts`, `provenance/store.ts` | ported | One table per view, so nothing switches between repositories. |
| `FreshnessBadge.svelte` | partly | Shown for the commit each worktree of the dashboard is on. This is an addition: Svelte shows it on commits, branches and pull requests, which are other surfaces. No dot-only form. |
| `workbench/` | partly | Only what the views above use. The task board, attempts and waves are the `tasks` surface. |

## Differences that hold everywhere

- Nothing watches the repository here. The host calls `WorkView::reload` when it
  changed. A change made in one tab reloads the other open tabs, except the
  cleanup plans, which are built only when asked for.
- Names, messages and patches are data. Characters that hide or reorder text are
  written out.
- A refusal by policy is shown in words. The harness store, its details and
  "push anyway after a secret scan" are missing here.

## What the host has to do

- Implement `WorkBackend`, and give it to the views in a `Host` with the
  preferences and the conflict drafts.
- Call `bind_keys` once.
- Act on `SurfaceEvent` and on `WorktreeEvent::Moved` and `WorktreeEvent::Gone`.
- Push what it hears: `reload`, `train_event`, `campaign_updated`,
  `race_updated`, `set_agents`, `set_ai`, `set_hidden`.
