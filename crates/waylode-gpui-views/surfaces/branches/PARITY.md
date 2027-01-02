# Branches: parity with the Svelte view

What `waylode-gpui-branches` does of `Sidebar.svelte`, `BranchList.svelte`,
`CommitComposer.svelte`, `BranchCleanupModal.svelte`,
`RemoteOpCancelPill.svelte`, the files they import, and the remotes and stash
parts of `RepoPanel.svelte`. The Svelte app still ships; nothing here replaces
it yet.

**The host adapter is pending.** There is no `waylode.rs`. `Backend` has one
method per `cmd_*` the Svelte view calls, and only the in-memory backend
implements it. The views have been driven by tests, never against a real
repository and never looked at on a screen.

States: **ported** works as in Svelte apart from the differences listed below,
**partly** lacks what is named, **missing** is not there and has no control.

## Components

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `Sidebar.svelte`: header, branch strip, working tree bar, fetch, pull, push, stash, rail, resize | partly | The sidebar cannot float over the workspace. No slide animation. |
| `Sidebar.svelte`: Git, Graph and Explorer tabs | missing | Only the Git part is here, so neither the switch nor its rail buttons are drawn. |
| `Sidebar.svelte`: worktrees | missing here | The native worktree list is in `src/sidebar` of the views crate. The host has to put the two together. |
| `Sidebar.svelte`: staged and unstaged lists, filter, stage and unstage all | partly | No language logos. A file cannot be dragged to a terminal. |
| `Sidebar.svelte`: scroll cue, footer slots | missing | |
| `SidebarPushMenu.svelte` | ported | The remotes are read before the menu opens, not while it is open. |
| `SidebarFileMenu.svelte`: stage, unstage, discard, ignore | ported | |
| `TrustExtensionBanner.svelte` | partly | The press sends the identity that was shown. Confirming the grant in a system dialog is the host's. |
| `RemoteOpCancelPill.svelte` | ported | |
| `BranchList.svelte`: groups, folders, pins, filter, tabs, locate, fold, create, suggest a name | partly | The list has a fixed height of 340 and scrolls in itself. |
| `BranchList.svelte`: rows, health, churn, tooltip | partly | No freshness badge. Times follow the kit's format, not the timestamp setting. One, two or three lines a row is set by the host (`set_row_layout`). |
| `BranchList.svelte`: branch and tag menus | ported | |
| `MergeBranchDialog.svelte` | ported | Every branch is listed; Svelte stops at 100. |
| Tag dialog | ported | |
| `HookRunNotice.svelte` | ported | |
| `CommitComposer.svelte`: message, template, amend, sign-off, signing, skip hooks, include unstaged, fixup and squash target, secret scan, verdict | partly | Verdict details are plain text, not Markdown. |
| `CommitComposer.svelte`: generated message | partly | The host chooses the model. The button does not name it, and there is no on-device Apple Intelligence path. |
| `CommitComposer.svelte`: check of the staged edits | partly | The blast radius panel is missing. |
| `CommitComposer.svelte`: session credit | partly | The host must supply the sessions (`set_sessions`). Without them no choice is offered. |
| `CoAuthorsPopover.svelte` | partly | The host must supply recent authors (`set_recent_authors`). A name and address can always be typed. |
| `IdentityPrompt.svelte` | ported | |
| `AgentCommitMenu.svelte` | ported | |
| `BranchCleanupModal.svelte` | ported | Asks before it deletes, and names each branch. Svelte deletes at the press. |
| `RepoPanel.svelte`: remotes, fetch options, pull strategy, auto-fetch | ported | Changes that take something away ask in a dialog, where Svelte arms the button. |
| `RepoPanel.svelte`: stash, previews, backups | ported | The preview colours lines by their first character. It has no syntax colours. |
| `RepoPanel.svelte`: submodules, repository config, local exclude | missing | |

## Actions

| Action | State |
| --- | --- |
| Checkout, and detached checkout of a tag | ported |
| Create, orphan, rename, set and unset upstream | ported |
| Move a branch to a commit, with undo | ported |
| Delete a branch, force after a second question, with undo | ported |
| Delete on the remote | ported |
| Merge: default, fast-forward only, squash | ported |
| Compare, filter the history, open a stash as a diff | ported; sent as `HistoryRequest`, which the host must act on |
| Push, force push, push anyway after a secret scan | ported |
| Push where the destination is not settled | ported; asks with the address shown |
| Fetch, prune, prune tags after showing them, deepen, unshallow | ported |
| Pull: fast-forward only, rebase, merge, autostash | ported |
| Stop a fetch, pull or push | ported |
| Discard, with undo through its stash | ported |
| Stash: save, apply, apply and remove, delete, branch, clear, bring back | ported |
| Commit, commit all, amend, fixup, squash | ported |

## Differences that hold everywhere

- Undo and "Push anyway" are buttons on a notice in the view, because kit toasts
  carry no action.
- If the person kept writing while a message was generated, their text stays and
  the generated one is shown beside it. Svelte replaces the text.
- A button that is off while something runs keeps the keyboard.
- Automatic fetching runs while the view's `Repo` lives. The kit does not say
  whether the window is hidden, so it does not pause or slow down then.

## What the host has to do

- Make one `Repo`, point it at the open repository with `Repo::open`, and give it
  to `Sidebar` and `RemotesView`. Call `Repo::refresh` when files change on disk.
- Call `bind_keys` once, after the kit's.
- Act on both `SurfaceEvent` and `HistoryRequest` from each view.
