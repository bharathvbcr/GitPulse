# GitHub: parity with the Svelte view

What `waylode-gpui-github` does of the GitHub page: `GitHubPanel.svelte`,
`src/lib/components/github/**`, `FirebasePanel.svelte`,
`ForgeImportModal.svelte`, `PrInboxView.svelte` and the modules of
`src/lib/github`. The Svelte app still ships; nothing here replaces it yet.

**The host adapter is pending.** There is no `waylode.rs`. `GitHubBackend` has
one method per `cmd_*` these Svelte files call, with types mirrored by hand in
`src/wire`, and only the in-memory `MemoryBackend` implements it. The view has
been driven by tests, never against GitHub, Google or a real repository, and
never looked at on a screen.

States: **ported** works as in Svelte apart from the differences listed,
**partly** lacks what is named, **missing** is not there and has no control.

`GitHubView` is the page of one repository; a host makes another for another
repository. `ReviewRequestsView` is the Fleet view's list of review requests.

## Components

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `GitHubPanel.svelte`: header, CI, repository picker, refresh, background refresh | ported | The picker is a menu. |
| `GitHubPanel.svelte`: pull request list, states, pages, search, presets, facets, sort, stacks, merge order, risk, queue times | partly | No freshness badge on a row (`FreshnessBadge.svelte`): its evidence is in a store this crate has no access to. |
| `GitHubPanel.svelte`: issues, workflows, runs, releases | ported | Cancelling a run asks first; the web view cancels at once. |
| `GitHubPanel.svelte`: pull requests of every repository | ported | A checkout is matched by asking the host for its repository. One that could not be read has no "Open in repository". |
| `GitHubRemotePicker.svelte` | ported | |
| `PullRequestDetail.svelte` | partly | No slide-in transitions. See the rows below for its parts. |
| `PullRequestDiffViewer.svelte` | partly | No syntax colours, so no switch for them. One file is drawn at a time in a pane of fixed height. |
| `PullRequestBody.svelte` | partly | A `#12` inside Markdown is plain text, not a link to that pull request. Task boxes are listed under the description, not ticked in place. Long text is folded by its length, not its height. Pictures are not drawn. |
| `PullRequestText.svelte`, `PullRequestHoverCard.svelte` | missing | References in plain text are not links, and no card appears on hover. |
| `PullRequestChip.svelte` | missing | Used only on other pages (branches, worktrees, sidebar, commits), which are other crates. |
| `PullRequestByline.svelte` | ported | |
| `PullRequestCreate.svelte` | ported | Branches are picked from menus. |
| `PullRequestEditForm.svelte` | ported | |
| `PullRequestStackNavBar.svelte` | ported | |
| `ReviewThreadCard.svelte`, `SuggestionBlock.svelte` | ported | No syntax colours in a suggestion. |
| `RunFailureDetail.svelte` | ported | |
| `ManviReviewSection.svelte`, `AiReviewPanel.svelte` (as used here) | ported | |
| `PrOrchestrationPanel.svelte` | ported | |
| `mergePreflight.ts` | ported | |
| `IssueTaskActions.svelte` | partly | Tasks are read when the page opens and when the host calls `tasks_changed`; the web view follows the task store live. |
| `ReleasePublish.svelte` | ported | "Publish anyway" after a secret scan asks once more. |
| `OutgoingCommitReview.svelte` | ported | |
| `FirebasePanel.svelte` | ported | A deploy asks in a dialog that names the project, backend and commit. The web view arms the button instead. |
| `DeliveryTimeline.svelte` (as used here) | ported | |
| `ForgeImportModal.svelte` | ported | An import registers this repository with the task store first. The web page opens this dialog without a repository, so its import does not reach the board. |
| `PrInboxView.svelte` | ported | As `ReviewRequestsView`. |

Notifications and sign-in have no component of their own in the Svelte page.
Runs that went red are announced in the page, and a missing or signed-out `gh`
is what the host says in its error. Saving GitLab, Bitbucket, Linear and Jira
tokens (`cmd_integration_token_*`) is in Settings, and is not here.

## What the host has to do

| Event or call | Purpose |
| --- | --- |
| `GitHubEvent::Surface` | Links, toasts, copies, moves to another page, and a repository that changed. |
| `GitHubEvent::HandToAgent` | Put text in the terminal agent's prompt or a Manvi thread. Much of it was written by other people: never send it by itself. |
| `set_active` | Background reads stop while the page is hidden. |
| `set_open_checkouts` | Lets the inbox open other repositories here. |
| `checkout_changed`, `tasks_changed` | Read again after a change made elsewhere. |
| `show_pull_request` | Open one from another page. |

Policy verdicts are shown after each change but are not recorded in a policy
history: no event carries them.

## Rules ported with their test cases

`src/model` holds the rules of `agentHandoff`, `checkActions`, `checkLogs`,
`compareUrl`, `contextMerge`, `inboxModel`, `localCheckout`, `manviRefusal`,
`manviReview`, `mergePlan`, `prActions`, `prAgentPrompt`, `prDetailView`,
`prPresentation`, `prStackChain`, `prVelocity`, `prViewedSync`,
`pullRequestPlacement`, `remoteFilter`, `reviewThread`, `runActions`,
`runLifecycle`, `suggestions` and `untrustedText`, with those of the diff,
comment draft, delivery, Firebase, forge and issue task modules that the page
uses.

Not ported:

- `githubGlance`, `branchPullRequests`, `commitPullRequest`,
  `currentPullRequests`, `openPullRequest` and `pullRequestMatch`, which serve
  other pages.
- `pullRequestReads` and `knownPullRequests`, the store of pull requests that all
  pages share. This view tells no other view what it read.
- `pullRequestRefs` and `pullRequestLink`, the links on `#12` in text.

Different on purpose:

- Nothing read from GitHub is kept after the view is dropped. The web page keeps
  the last answer per repository and shows it while it reads again.
- Unsent text and viewed marks keep their web names and shapes, but this is
  another store: nothing is carried over by itself.

## Keyboard

`/` goes to the filter, `j` and `k` move between pull requests, Enter opens or
folds one, Escape leaves the field, then the form, then the pull request, then
the filter. In a diff the arrows or `j` and `k` move by line, Shift extends the
lines, and Enter or `c` comments on them.

## What the tests do not show

They run in a headless window that measures text but does not draw it. Colours,
fonts, icons, a screen reader, dragging over diff lines with a real pointer, and
very large pull requests have not been tried. The model reviews, applying a
suggestion, the Bitbucket and Jira forms and looking at commit ranges have tests
for their rules but none that presses their buttons.
