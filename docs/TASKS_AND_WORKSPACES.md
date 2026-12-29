# Tasks and workspaces

Waylode is the successor to the deprecated
[LiquiTask](https://github.com/bharathvbcr/LiquiTask) workbench. Use this app —
not LiquiTask — for new boards and agent handoff.

Profile tasks and briefs are **Manvi** workbench modules. Repository execution
tasks and leases shown in **Work → Dashboard** are **DevCouncil** store modules.
Waylode presents both; it does not reimplement them.

Use **Tasks**, beside Fleet above the repository tabs, to organize work across
repositories. Use **Work → Tasks** for the active repository. The command palette
also provides **Open Tasks — global and workspace Kanban boards** and
**Open repository Tasks — issues, bugs and features**.

## One task, several boards

| Scope | What appears |
| --- | --- |
| All | Tasks across the profile |
| Workspace | Tasks assigned to that home workspace or linked to a member repository |
| Repository | Tasks linked to that repository |

These scopes show the same saved records. Editing a task changes it in every
relevant board. Saved workspaces retain membership independently of open tabs;
adding an open repository through the workspace or task editor registers it when
necessary. Closing its tab does not remove its membership.

A saved task needs at least one linked repository and a primary repository.
An optional home workspace groups it without replacing those repository links.
Repository execution tasks and leases shown in **Work → Dashboard** are separate
from these profile task records.

A workspace with no member repositories still creates tasks. The board says so
rather than withdrawing the action — the navigator marks the workspace
**· Empty**, the header repeats what the sheet will ask for, and the sheet's
first control is where a repository is linked. **New task**, the empty board's
own button, the column **+**, quick add and the sheet all read one answer, so
none of them can offer what another refuses.

## Create and organize

The fastest way in is the **quick add** line above the board. Type a title and
tag the rest inline; the preview under the field shows what will be created
before you press Return:

| Marker | Sets | Example |
| --- | --- | --- |
| `!` | Priority | `!urgent`, `!high`, `!1` |
| `#` | Label (repeatable) | `#ci #flake` |
| `@` | Owner | `@ada` |
| `~` | Task type | `~bug` |
| `^` | Repository | `^gitpulse` |
| `due:` | Due date | `due:friday`, `due:tomorrow`, `due:2026-10-02`, `due:+3d` |
| `::` | Description | `Fix the retry loop :: it drops the last attempt` |

Markers alone never create a task — a line with no title is refused and says so.
Shift+Return opens the full editor with everything already parsed, and `a`
focuses the field from anywhere on the board. Where the scope supplies no
repository — an empty workspace — the line needs `^name`, and the refusal names
both that marker and Shift+Return rather than only failing.

The line has two modes, and the choice is remembered per profile and restored by
**Reset board view**. **Manual** saves what you typed. **Draft** saves exactly
the same task and *then* asks the configured model for a title and description,
opening **Quick Enhance** on the new task so you can accept or reject them. Three
things follow from that order, and the preview states them before you press
Return:

* The card reaches the board carrying your own words. A line with no title is
  refused in this mode too, so a placeholder task never exists.
* The markers are never in scope for the model. It can propose a title and a
  description and nothing else, so priority, labels, owner, type, repository and
  due date are whatever you typed.
* A model that is not configured, cannot be reached, or is refused costs you
  nothing: the task is already saved, and the sheet says what went wrong with
  the same **Retry Manvi configuration** and **Start again** controls the editor
  has. Closing the sheet keeps the suggestion in history.

For anything longer:

1. Choose a scope and select **New task**. **Repositories** leads the sheet,
   because a task cannot be saved without one. Then enter a title and
   description, or use notes to seed them.
2. Set its type, status and details: priority, severity, owner, due date, labels,
   acceptance criteria and optional home workspace. They sit in the second
   column, beside the description, for a draft and a saved task alike.
3. Save, then use **Board** or **List** to organize the same results. Statuses are
   Backlog, Ready, In progress, Review and Done.

### Choosing repositories

One control links repositories and picks the primary among them. It is a
dropdown, and its closed label is the answer: "2 repositories linked · primary
Waylode", or "No repository linked yet — a task needs one." Open it to check a
repository to link it, then choose **Primary** on any linked row; the label
updates without the dropdown closing, so linking several in a row is one
gesture. Past six repositories it offers a filter; a linked repository is never
hidden by it, and is marked **Linked** when it is only on screen because you
linked it. Repositories keep catalog order, so a row cannot move out from under
the pointer that just checked it.

The dropdown closes on Escape — without closing the task behind it — on a click
outside, and when the sheet scrolls, because a popover that outlives the control
it is anchored to lies about what it is editing.

When the task has a home workspace, its member repositories are marked **In
workspace**. Linking one that is not a member is allowed and the sheet says so —
on the sheet itself, not inside the dropdown, because it is a consequence of the
current links and something to act on rather than something to go looking for —
with **Add to workspace** to close the gap. Nothing is joined silently. A
membership the sheet could not read is reported as unread rather than drawn as
an empty workspace.

The navigator's **Repositories +** adds to the profile, and in a workspace scope
it also joins what it adds to that workspace — its label names the workspace, as
does the confirmation. It offers the repositories already open in Waylode, the
registered ones that workspace has not joined yet, and a folder picker.

A saved task's sheet has three panes. **Task** is the whole task in two columns:
on the left, repository links, title, description and acceptance criteria, with
the model's suggestions under the field each one would replace; on the right,
status, priority, type, severity, due date, owner, labels, home workspace,
notifications, and the drafting controls and suggestion history that produce
those suggestions. Writing a task, scheduling it and asking for better wording
are one sitting, and they used to be three panes — with the AI pane's output
drawn on the Task pane, so you pressed a button on one pane and read the result
on another. On a narrow window the two columns become one, in that order.

**Agent** hands the saved revision to a coding agent and lists that task's runs;
it stays separate because launching something that will act on the work is a
different decision from writing it.

**History** lists the task's saved revisions, newest first, and what each one
changed, field by field (`TaskHistoryPane.svelte`, `taskRevisionDiff.ts`). It
only reads, and the store does not record who made a save.

A new task has only the first pane and no tab strip.

The board header is organized into two rows (`PageHeader.svelte`, `TaskBoard.svelte`):
a **title row** (search and syntax help, **Inbox** / **Archive** / **Refresh**, and
**New task**) and a **toolbar row** (`Board | List`, **Filters**, **Views**, and
**View** on the left; **Suggest next**, **Organize**, and **Auto (Manvi)** on the
right). **View** chooses the layout, how tightly cards pack, which of the
five columns are on screen and which chips a card carries. The choices are saved
per profile and **Reset board view** restores all of them. Hiding a column does
not hide its work silently: a banner names how many tasks are in the columns
currently off screen, and the board refuses to hide its last column. When tasks from
hidden repositories are excluded, the notification banner explicitly names which
repository is hidden.

**Run in waves**, under **Suggest next** on a repository board, starts the top suggested tasks, verifies
each one when its agent is done, merges the ones that pass and then takes the
next ones (`WavePanel.svelte`, `waveLaunch.ts`). A wave goes on while Waylode is
open, also with the window hidden. If Waylode closes in the middle of one,
**Suggest next** shows it the next time: its tasks, the phase each was in, and the branch
and commit each is at now. Nothing starts or merges until you choose. **Resume**
goes on where the wave stopped and verifies every finished task again, at its
current commit, before anything is merged. **Stop** ends the wave and keeps the
branches and worktrees. A wave whose record can't be read is shown as well, with
**Stop** only.

**Inbox** opens the attention notification drawer (`AttentionInbox.svelte`,
`attentionDismiss.ts`). Each notice row offers **Open** and **Dismiss**; a
dismissed notice leaves **Active** and **Unread** while remaining under **All**,
where **Restore** brings it back, and the board refreshes its unread corner
badge immediately.

### Column paging, automatic fill, and live on-screen refresh

Each column initially reads 30 tasks, after which `fillBoard` (`boardPaging.ts`)
automatically pages the rest of every column through `fillColumns` — 200 cards per
request, one page from each column in turn, up to `MAX_CANDIDATES` (2,000) cards —
folding each page in only while the column still ends at the cursor it was read from.
Selecting **Load all** in a column header (or **Stop** while paging) controls manual
column loading, and reloads of a filled column read 200 cards at a time. Live task
surfaces (the board, archive dock, attention inbox, and Remote task list) use
`liveOnScreen` (`liveLoader.ts`), pausing only when the document is hidden so agent
writes arriving while the window is on screen (even unfocused) refresh the board in
place. Card verification verdicts are queried in sequential chunks of 256 IDs
(`getBoardVerdicts`), preventing host-side request rejection when the board displays
large task volumes.

**Archive** files a task away from the board, in whatever column it is in. It
is on a card's right-click menu beside Delete and on the selection bar for a
batch. It sets the task's own archived flag and leaves its status alone:
finishing a task keeps it in Done, and a Done task is archived only when you
archive it. The row is disabled for a task already archived rather than
spending a revision on nothing — a mixed selection archives only the part that
is not. [ARCHIVE_SEPARATION.md](ARCHIVE_SEPARATION.md) records the store
change (dc-store schema 11) behind this, including the upgrade that archives
every task that was Done before it.

**Archive**, opened from the Tasks bar beside the Backlog and board controls (Inbox merged into Backlog in workbench schema 16; schema 17 adds cross-repo queue, GitHub issue sync outbox, and DAG readiness tables), holds the scope's archived tasks. It
states that rule above the list whether or not the list is empty. It has its
own search and **Load more**, and its header badge is the store's total for the
scope rather than the page on screen. Tasks are listed most recently completed
first, stamped with when they were completed (or last changed, for one archived
before it was done). Select rows to **Restore** them — back to the column they
left, with their status unchanged — or delete them; both go through the same
confirm-and-retry dialog as a bulk change from the board, so a lost reply is
reconciled the same way. A write refreshes every page already loaded in place,
so the list keeps your scroll position. While the window is in the background
the query is deferred, and the panel says that rather than showing an empty
archive.

The panel's **Deleted** view lists the scope's deleted tasks, most recently
deleted first. Restoring one brings the same task id back to the board at the
column it was deleted from, checked against the revision its deletion wrote, so
a task changed since is refused rather than restored over.

The rows are the only part of that panel that scrolls, and the actions a
selection enables are pinned below them: ticking a row shows Restore and Delete
without scrolling for them.

A search — words, filters, or a **Filters** choice — switches the board from
per-column pages to one candidate set for the scope: its tasks in board order,
200 at a time, plus one full-text read of the store for the search's most
selective word, so descriptions are matched too. Words are ranked locally over
title, labels, type, owner and repository, finding word forms, related software
terms ("login" finds "sign-in"), parts of words and close spellings. This is
lexical ranking, not embeddings. Every word must match; `login OR signin`
accepts either, and `"sign in"` needs the phrase in the title or a label. When
no task has every word, the ones with some are shown and the line under the
search box says so. That line also says how many tasks were read; a partial
answer offers **Load more tasks** and never reads as complete. Matches order by
**Relevance** or **Board order**; cards cannot be dragged or moved with the
keyboard under Relevance. Typing re-ranks what is loaded without a request; a
single repository (`repo:` naming exactly one, or the Filters repository) on the
global board is read from that repository alone. The box completes filter names
and values as you type.

The box also takes filters, which the board applies to every candidate and
never sends to the store — the store would search for their words:

| Filter | Matches |
| --- | --- |
| `is:bug` (also `type:`, `kind:`; `is:bugs` works) | Type |
| `priority:high` (`urgent`, `high`, `normal`, `low`, `p0`–`p3`) | Priority |
| `status:review`, `status:in-progress`, `status:open` | Column; `open` is anything not Done |
| `is:open`, `is:closed`, `is:unassigned`, `is:overdue` | The status, owner and due filters above, as GitHub spells them |
| `repo:gitpulse`, `repo:acme`, `repo:code/gitpulse` | A linked repository: part of its name, a whole folder, owner or host in its path or remote, or — with a `/` — any part of it |
| `owner:pat`, `owner:none` | Owner, or unassigned |
| `label:ci`, `label:"needs review"`, `label:none` | Label, or unlabelled |
| `severity:high`, `severity:none` | Severity |
| `due:overdue` (`soon`, `later`, `none`, `any`) | Due date |

Several filters on one key match either (`is:bug is:feature`, or the comma list
`is:bug,feature`); filters on different keys must all match. A leading `-` excludes (`-label:ci`), and `-word`
hides cards whose title contains the word. Quote a filter (`"is:bug"`) to search
for it as words. A filter the board cannot read — `priority:huge`, an unknown
`todo:fix`, an `OR` with nothing to join — is reported under the search box and
not applied. Each applied filter shows as a chip that removes it (a comma list
is one chip), and the quick filters (**Bugs**, **Urgent**, **Overdue**,
**Unassigned**, **Open** …) add or remove theirs. **?** beside the box lists the
syntax. A saved view keeps the search, filters included. The archive's search
uses the same parser: the store is sent its required words, and filters, `OR`
alternatives and phrases are checked against its loaded rows. Changing any filter clears
the selection, so a bulk action never reaches a card the filter has hidden.

**Filters** also narrows the board by priority, type, owner, label, due date
and, on the global and workspace boards, repository. **Due soon** means from now
through the next seven days; overdue tasks have their own filter. Facet choices,
search filters and **Select all** use the loaded candidates: while a search is
on, column counts are matches, and the line under the search box says how many
of the scope's tasks were read; **Load more tasks** reads the next 200 (up to
2,000). An empty answer over a partial read says so rather than claiming the
profile has no matches.

The navigator's **Find workspace or repo** box narrows its rows by name, and a
repository's by its path or remote as well, by the same rule as `repo:` — so
`git` finds repositories named for it, not every repository whose path ends
in `.git`. The open board's row stays listed
while it is filtered, workspace reordering waits until the box is cleared, and
Escape clears it. It searches the rows the navigator has loaded; **More** loads
the rest. The **Repositories** heading's sort menu orders loaded repository rows
by **Name, A to Z** (the default), **Name, Z to A**, **Open first**, or
**Recently added**, remembered per profile and restored by **Reset board view**.

Click a card to edit it. Command/Ctrl-click toggles selection; Shift-click selects
a visible range. Right-click a card, or press Shift+F10 on a focused card, for
Open, Quick Enhance, **Send to agent**, Duplicate, Copy, Move to, Set priority,
**Due**, **Owner**, **Labels**, **Archive** and Delete. A value submenu lists every choice with
the current one ticked and disabled, so the menu says what a task is as well as
what it could become; typing jumps to a row. Single-task actions disappear for
multiple selections. Duplicate opens a draft for review and save. Right-click an
empty column to create a task with that status.

Drag cards to change status or position. Bulk status/priority edits can partially
succeed; the board reports failures. They are not a transaction across all tasks.

## Draft and review with Manvi or Apple Intelligence

In the editor, **Draft with Manvi** uses notes; **Improve with Manvi** uses the
task text. Waylode saves the task first, then asks the configured Manvi provider
and model for title and/or description suggestions. A linked repository and a
title or notes are required. **Save task** also works with notes alone: the first
line supplies a missing title and the notes are appended to an existing
description. Extracted notes are cleared so a later save cannot reapply them over
accepted wording. Oversized combined descriptions are refused without discarding
the notes.

On a Mac running Apple Intelligence, an engine picker appears beside the drafting
controls and **Apple Intelligence** writes the text on the device instead: nothing
to install, and no text reaches a socket. It is an engine for the same proposal,
not a different feature — the suggestion is reviewed, accepted, undone and kept in
history exactly as a Manvi one is, and the history records which engine wrote each
revision. A build without Apple's Foundation Models framework shows no picker at
all; a Mac that has Apple Intelligence switched off, still preparing the model, or
that cannot run it shows the option with that reason and keeps Manvi selected.
Very long tasks are refused before the model runs, with the limit named.

The assist section names the model it would use and links to **Local model
servers** to change it. This uses Manvi's task provider configuration,
independently of the application header's model selection. Missing configuration
is shown before generation; no model or endpoint is substituted.

The proposed title and description appear beside their editable fields. Choose
**Use this title**, **Use this description** or **Use both**. **Not now** hides the
suggestion while retaining it in Manvi history. Field locks prevent enhancement
of the locked title or description; acceptance requires saved edits and checks
the saved task revision.

Every attempt a task has had is in the **Suggestion** dropdown beside them, each
row naming its number, state, model, time and the task revision it was written
against — enough to tell two runs of one model apart. Changing the selection
always shows that attempt's text straight away; when the accept buttons are
already beside the fields the review shows the difference without offering a
second way to accept it, so the two cannot disagree. An attempt that cannot be
applied — superseded by a newer task revision, already accepted, or blocked by a
field lock — says which of those it is instead of quietly having no button. The
list loads the 30 newest and reports how many of how many are on screen;
**Load more** pages without moving your selection. A running suggestion blocks another generation from the
same surface. If an action's reply is lost, **Retry pending action** reconciles
the same request before editing or closing. Once acceptance is confirmed, a failed
task refresh retries only the read.

**Quick Enhance** opens a separate sheet for an existing task. It exposes details
omitted from compact cards, lets you select unlocked fields, and shows proposal
history with **Apply enhancement** and dismissal controls. It is also where a
quick-added task lands when the line was added in **Draft** mode, with its
suggestion already being written. It shares the editor's
enhancement review and retry lifecycle. Automatic suggestion
settings are separate from this manual request; generated text still needs review.

## Copy or launch an agent

**Copy for agent** adds task instructions to a brief; it does not launch an agent.

Those instructions are the whole prompt: a run started from the handoff form
sends only the task identity to Manvi, and a clipboard copy is pasted into a
session that has never seen this repository. They say three things — how to
read the fields, that the author's wording is evidence to keep rather than
paraphrase, and which of this project's own tools to orient with (the
`waylode-*` (plus legacy `gitpulse-*`) and `devmap-*` skills, and the `waylode_*` and `devmap_*` MCP
tools, each called with the repository's absolute `repo_path`). The skills
named there are asserted against the directories that ship them, so the list
cannot fall behind.

| Copy source | What is copied |
| --- | --- |
| New, unsaved task | Current draft fields with extracted notes, explicitly labeled as an unsaved draft |
| Saved task editor | The saved revision; unsaved edits are excluded and the copy feedback says so |
| Board selection | Up to eight saved task briefs per action, with partial results reported |
| Context menu → Copy → Saved brief | The canonical saved brief without the extra agent instructions |

An unsaved draft can hold more text than a saved task's 64 KiB description,
because notes are kept whole until the save boundary reports them. When a
draft copy has to cut one, the packet says how much it kept rather than ending
mid-sentence.

Saved briefs include the task, ordered repository references and home workspace
with their revisions. Stale or incomplete snapshots are refused. Save edits
before copying if they should be part of the agent's brief.

**Send to agent** on a card, and the **Agent** pane of a saved task, are the same
form: agent, connection, working checkout and permission mode. The checkout is
offered rather than typed — a repository tab Waylode already has open, or the
folder beside that repository's git directory, marked as derived. The form
re-reads the saved task and refuses a revision that changed elsewhere, locks
every control while a preparation outcome is unknown so a retry replays that
exact request, and remembers the agent, connection and permission mode for the
next launch. `Bypass permissions` is the one setting never remembered: it has to
be chosen again, with its acknowledgement, for every attempt.

**Model for this launch**, under a terminal handoff, sets the model — and for
Claude Code the effort and advisor, for Antigravity the effort — for this one
attempt. A blank field keeps the default from Settings; a filled one replaces
just that field. The result is recorded on the attempt and shown on its row,
and the terminal starts with what was recorded, not with whatever the default
is by then. It is not remembered for the next launch. A managed attempt takes
none: Manvi sets its model, so the fields are not offered there.

The task sheet's **Checklist** keeps items with their own done state, and
**Linked tasks** names other tasks as its parent, ones it blocks, related
work or the task it duplicates. Both are part of the agent's brief, and a link
reads from both ends: the other task's brief lists this one as a subtask or as
blocking it.

Task run controls prepare a saved revision and the selected checkout before
launch. A terminal handoff opens a dedicated task-bound session in the existing
[terminal dock](TERMINAL.md). It runs under that CLI's configured permissions;
finishing the process does not accept the task or mark it Done.

The agent marks it Done itself. Its launch prompt tells it to call
`waylode_complete_task` on the Waylode MCP server once every acceptance
criterion is met and its verification passed, using the id on the brief's
`Task:` line, or to move it to **Review** and say what remains when it is not
finished. Only the status changes; the agent's summary of what it changed and
how it verified it is appended to the task's **Logs**, and the board picks the change
up as it does any external write. An agent never reopens a task that is already
Done, and an agent without the Waylode MCP server configured cannot move it at
all — the card then stays where it was for you to move.

An agent filing work keeps the board small. `waylode_add_task` refuses a new
card while an open card looks like the same work (two shared title words, or one
and a shared label), and lists those cards. The agent then folds its work into
one of them — rewriting its title, description and criteria with the old content
plus the new, while its column, priority, owner, labels and logs stay as you
left them — or, having read them, names every one to say its task is separate.
Done cards never count. Importing a `tasks/` folder is not checked.

An agent can merge duplicate cards into one with `waylode_merge_tasks`: the
card that stays gains a `## Merged from …` section per merged card, their
acceptance criteria and labels, and the most urgent priority, severity and due
date among them, and the merged cards are deleted with the reason and the
target in their history. An agent never deletes or merges away a card another
agent is running, unless that agent is itself or you asked, and never changes
a title or description you locked. An agent launched on a card that was
merged or deleted is told where its work went.

You can run the same merge from the board: select two or more cards of one
repository and press **Merge…** on the selection bar, choose the card to keep
and say why. It is the code `waylode_merge_tasks` runs — same order of
writes, same refusals (a card changed since the board drew it, one shared with
another repository, a target that is archived or Done) — and checklists and
links are folded into the kept card too. When a merged card's reason is
recorded but its delete then fails, the result is a partial merge that names
that card and says running the merge again finishes it; it is never reported
as a merge that did not happen. A card deleted elsewhere in the instant
between the merge's last check and its first write is the one window the
merge cannot close; that card is recoverable from the archive's Deleted view.

An agent can also delete a card, with `waylode_delete_task`, when the task
should not exist — a duplicate, or one it merged into another. It must give a
reason, which is added to the task's **Logs** before the delete, so the task's
history says why it went. It is the same delete as the board's own: the card
leaves the board, its id is never reused, and its history stays in your Waylode
profile. An agent cannot bring a deleted card back, cannot delete a card of
another repository, and cannot delete a card linked to more than one repository.

### Running several tasks at once

One working tree holds one agent; a repository can hold several. Tick **Run in
a new worktree** and Waylode creates `.gitpulse/worktrees/<task>-<id>` in the
repository's main checkout on a new `gitpulse/<task>-<id>` branch from the
selected checkout, keeps that folder out of `git status` through
`.git/info/exclude`, and runs the agent there. When the selected checkout
already has an agent, the form says which task holds it and selects a new
worktree for you. If the attempt is refused, the worktree and its branch are
removed again; once it is accepted, the worktree is the agent's and stays until
you remove it from **Worktrees**. How many attempts may be live at once across
the profile is yours to choose: **Settings → Agents → Agents running at once**,
from 1 to 64 (8 until you change it). It applies to the next launch, and a
launch refused because the profile is full says where to raise it. Terminal
and managed attempts count alike; Manvi's managed runner refuses only past the
same 64. A terminal attempt also needs a free terminal session (**Terminal sessions
open at once**, 32 across repositories unless you change it), and when none is
free its terminal waits, saying so, until one closes or you raise the limit. Each attempt's terminal waits in its repository's dock if you navigate
elsewhere while it opens.

An attempt holds its checkout until its process is known to have ended. If
Waylode crashed or was force-quit while an agent ran, the next start — or the
next launch into that checkout — releases the attempt once its agent process is
provably gone, and the inbox says so. **Release checkout** on a run asks for that
check directly; an agent known to be running is never released, and the
answer names its process. A run that never recorded its agent's process may still
run in the terminal host of an earlier Waylode version. Those hosts are asked
again; when one cannot be asked, the run is kept until you confirm its release. A managed attempt that was never activated recorded
no agent process, and is judged by what every Manvi does with one: Manvi stops
its provider before recording it unresolved, and gives up on an attempt not
activated within five minutes. So an unactivated attempt recorded unresolved is
released at once, and one still starting is released ten minutes after its
claim — or sooner, once the Manvi that claimed it is provably gone (its owner
names that process, since Manvi 18fc2c6). This needs no particular Manvi
version, so attempts claimed by an older Manvi no longer stay held.

None of those releases is final while anything still works in the attempt's own
worktree. The recorded agent process being gone — or the Waylode or Manvi that
launched it — says nothing about a descendant that left its session (`setsid`,
a double fork, `nohup`), and a launch that crashed between starting the agent
and recording it recorded no process at all. Such a process keeps the directory
it was started in, so an attempt in `.gitpulse/worktrees/` is released only
when no process is working inside it, and the answer names the ones that are.
A run in your own checkout is not scanned that way — your shells and editors
live there — which is one more reason agents get their own worktree.

Managed runs use a separate Manvi host protocol for configuration checks,
structured questions/approvals and completion receipts. A saved decision and its
delivery to the provider are separate states. Terminal handoffs do not produce
those structured callbacks. Full crash recovery remains a qualification gap; see
the [implementation contract](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/AGENTIC_WORKSPACES_PLAN.md) and
[architecture](ARCHITECTURE.md#agentic-workbench-implemented-core-broader-qualification-in-progress).

### Reviewing an attempt before it is merged

A repository can require that a person review an agent attempt's commits
before they land: **Merge review** on an attempt's worktree turns it on for
that repository, and shows the attempt's commit range and its review. With it
on, merging or cherry-picking an attempt's branch — from the panels, the
attempt's **Merge** button or the Waylode terminal — is refused until someone
approves exactly that range, or records a merge without review and says why.
A commit after the approval needs a new one. See
[AGENT_OUTPUT_REVIEW.md](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/AGENT_OUTPUT_REVIEW.md).

### Providers with a managed lane

Codex and Claude Code. Grok and Antigravity are terminal-only, and the limit is
mechanical rather than editorial: a managed run needs an adapter in the harness
that speaks that provider's own session protocol. The three places that decide
this — the renderer's choice, the Rust workbench's gate, and the harness's
adapter set (`ManagedProviders` in Manvi's `codingagent`) — are held in
agreement by `managed-provider-parity-contract`.

Decided per provider on 2026-10-08, against each CLI's own help and documentation:

- **Grok — terminal-only, for now.** Grok's CLI has a route an adapter could
  speak: `grok agent stdio` runs it as an ACP agent over JSON-RPC on stdio, and
  `-p --output-format streaming-json` streams NDJSON events. Neither is the
  protocol Manvi's adapters speak (Claude's stream-json control channel,
  Codex's app-server JSON-RPC), and xAI does not publish the event schema, so
  an adapter would be a new protocol implementation qualified against a live
  account, not a configuration of an existing one. It stays terminal-only
  until that adapter is built; ACP is the route it would take.
- **Antigravity — terminal-only.** Its CLI (`agy`, 1.3.1) accepts
  `--input-format stream-json`, but documents no way to route a tool approval
  over stdio: the only permission control it offers is skipping permissions
  altogether. A managed lane exists to put each approval in front of a person,
  so a provider that can only run unattended or in its own terminal has no
  managed lane to offer.

A provider callback the managed lane does not answer — Claude's
`request_user_dialog` or `elicitation`, or any Codex method its adapter does
not handle — is refused, nothing reaches the decision queue, and the refusal
is the run's recorded reason. Manvi's `serve_managed_refusal_test.go` drives
one of each per provider through `manvi serve --workbench-db` and reads the
reason back from the run record. Writing it found that seven Codex request
kinds were recorded as "Codex callback has no matching active turn" instead of
naming the method; Manvi `6df0909` fixes the order of those checks.

Two things differ between the two managed providers, and both are visible in a
run's recorded effective configuration:

- **Sandbox.** Codex runs inside its own OS sandbox (`read-only`,
  `workspace-write`, or full access) and the recorded configuration names it.
  Claude Code has no sandbox, so the record says `none` with network access, and
  `inspect` is enforced by Claude Code's `plan` permission mode instead. A
  managed Claude run is *supervised*, not *confined*.
- **Model.** Codex reports its model when the thread is created, before the run
  is recorded. Claude Code names its model only once a turn is running, which is
  after the host has written the configuration and the store has made it
  immutable — so the field is empty for a managed Claude run, and the build
  identity (`claude-code/<version>`) is recorded in its place, read from the
  executable and then checked against the live session.

Repository settings files (`.claude/settings.json` and the `.local` variant) are
not loaded for a managed Claude run — only the operator's user settings are. A
checkout cannot widen the permissions of the run inspecting it, or empty the
approval surface the managed lane exists to provide. The project's
`CLAUDE.md`, rules, skills and MCP servers are not loaded either; Manvi asks the
agent to read the repository's `AGENTS.md` and `CLAUDE.md` itself.

> [!NOTE]
> Managed runs are verified on macOS only. Neither adapter uses a Unix-specific
> API, but both end-to-end tests are `#[cfg(unix)]`, so Windows is untried
> rather than known-good. See [platform coverage](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md#platform-coverage).

## Keyboard controls

These board shortcuts apply while focus is inside the board, outside editor
fields and dialogs. Card-specific shortcuts require a focused card.

| Key | Action |
| --- | --- |
| `/` | Focus task search |
| `n` | New task |
| `a` | Focus quick add |
| Command/Ctrl+A | Select visible loaded cards |
| Command/Ctrl+Shift+C | Copy selected tasks for an agent |
| `o` | Open the single selected task |
| Shift+F10 / Context Menu key | Open the focused card's menu |
| `e` on a card | Quick Enhance |
| Left / Right on a card | Move to the neighboring status |
| Delete / Backspace | Ask to delete the selection or focused card |
| Escape | Dismiss the menu or clear selection |

## Deletion and verification limits

Deletion asks for confirmation and removes the task from every board. History
stays in the store and queued suggestions are dropped; the archive's
**Deleted** view restores the same task id. Each board delete pass attempts at
most 50 tasks, and the Deleted view restores at most 50 selected tasks per
press: every task is its own store write with its own timeout, and the bound
keeps one press from queueing an unbounded run of them behind the board's other
reads. Failed and skipped tasks remain selected. An uncertain editor deletion
offers **Retry delete** to reconcile the same request before further editing.

This guide describes the current source paths in `src/lib/workbench/`,
`src/lib/ai/appleIntelligence.ts`, `src-tauri/src/ai/apple.rs`, `TaskBoard.svelte`,
`TaskEditor.svelte`, `TaskRepositoryPicker.svelte`, `TaskQuickAdd.svelte`, `TaskViewMenu.svelte`,
`TaskHandoffForm.svelte`, `TaskAgentPanel.svelte`, `TaskManviAssist.svelte` and
`QuickEnhanceSheet.svelte`. Whether a scope can hold a new task lives in
`taskCreation.ts`, the sheet's repository picker in `taskRepositories.ts`, and
the workspace membership write both the board and the sheet perform in
`openMembership.ts`. Unit and source contracts cover helpers and wiring;
the repository picker, the empty-workspace path and the workspace join are
driven through the real components by the `tasks` browser harness. None of them
prove native clipboard delivery, physical drag behavior, installed
provider permissions or OS notification delivery. The implementation contract
retains the broader planned features and their outstanding verification gates.
