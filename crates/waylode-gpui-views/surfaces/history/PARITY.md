# History: parity with the Svelte view

What `waylode-gpui-history` does of `HistoryView.svelte` and the files it
imports. The Svelte app still ships; nothing here replaces it yet.

**The host adapter is pending.** There is no `waylode.rs`. `HistoryBackend` has
one method per `cmd_*` the Svelte view calls, and only the in-memory backend
implements it. The view has been driven by tests, never against a real
repository and never looked at on a screen.

States: **ported** works as in Svelte apart from the differences listed below,
**partly** lacks what is named, **missing** is not there and has no control.

## Components

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `HistoryView.svelte`: three lists, filter, grep flags, pickaxe, coarsening, branch chip | partly | The full diff section belongs to the changes crate; "Open the full diff" emits `Go(Destination::Diff)`. |
| `CommitTable.svelte`: lanes, selection, keyboard, load older, failure and empty states | partly | No GitHub avatar images. Spacious density is not offered by the kit. |
| `CommitRow.svelte` | partly | No `Create fixup! commit` and `Create squash! commit`. |
| `CommitActionsMenu.svelte` | partly | The same two entries. |
| `GraphNodeTooltip.svelte` | ported | Its pointer arrow is not drawn. |
| `GraphNotices.svelte`, `GraphClipNotice.svelte` | ported | |
| `CommitReconciler.svelte` | ported | One selection holds the commit, so there are no two stores to reconcile. |
| `CommitDetails.svelte` | partly | No language logos on files. No author avatar beside the name; the graph draws one with initials. |
| `AiReviewPanel.svelte`, explain | partly | The host must supply readiness and the model (`set_ai`). Until it does, both buttons are off and say why. |
| Pull request chip | partly | The host must supply the open pull requests (`set_pull_requests`). Without them only the number in the commit message is offered. |
| `ReflogViewer.svelte`: reference picker, filter, moves | ported | |
| `ReflogViewer.svelte`: agent operations and undo | ported | |
| `SuspectsList.svelte`, `SuspectsQueryBar.svelte` | partly | See the next row. |
| `MissingToolNotice.svelte` | partly | Says that suspects are unavailable and why. Does not tell a missing tool from a missing or outdated index, and has no "Set it up", "Build the index" or "Rebuild it". |
| `RebaseModal.svelte` | ported | The message can be edited only when the action is Reword; for other actions Git would ignore the edit. |

## Actions on a commit

| Action | State |
| --- | --- |
| Copy SHA, copy message | ported |
| Create branch | ported |
| Move branch, with undo | ported; the undo is a strip in the view, because kit toasts carry no action |
| Reset (keep), after a preview | ported |
| Check out | ported |
| Cherry-pick and revert, one or several, with the parent question for merges | ported |
| Start bisect | ported; marking good or bad and ending a bisect are not part of the history view in Svelte either |
| Filter by author | ported |
| Restore a file at or before a commit, with the overwrite question | ported |
| Fixup and squash commits | missing; they need the composer |
| Create a tag | not in the Svelte history view; tags are listed and verified only |

## Deliberate differences

- The whole page of the graph is asked for at once. `cmd_get_commit_graph_slice`,
  session eviction and the strip cache are not ported. Large repositories have
  not been measured.
- Dates are shown in UTC, as the kit formats them. Svelte uses local time.
- Graph options sit in this view's toolbar and are kept under `history.options`;
  the pane height under `history.commitPaneHeight`. Values saved by the Svelte
  app are not read.
- The list of changed files is virtual, so there is no "Show more files" button.
- "Show the whole commit" is new: it returns from one file to the commit.
- The commit list is one Tab stop. The copy and unfold buttons in a row are
  reached by pointer; from the keyboard use the menu (Shift+F10) and Enter.
- One change runs at a time. While it runs, the other changes in the menu are
  off and name the one that is running.
- Dialog fields have no placeholder text, such as `feat/new-branch`.

## Layout

`model` holds the rules without GPUI and the cases of the TypeScript tests,
`wire` the types of the commands, `backend` the trait and the in-memory one,
`view` the GPUI part. `tests/history.rs` drives the view with clicks and keys.
