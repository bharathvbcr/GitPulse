# Archive separate from Done

A task's *archived* state is its own stored flag, independent of its status.
Finishing a task leaves it in the Done column; **Archive** files a task away
from the board in whatever column it is in; **Restore** brings it back to the
column it left, with its status untouched. Until dc-store schema 11 the two
were the same thing — a task was archived exactly when its status was `done`
— and this document was the plan for separating them. It now records what
shipped and why it is shaped the way it is.
[`scripts/archive-separation-contract.test.ts`](../scripts/archive-separation-contract.test.ts)
pins each claim below to the vendored source.

## The store (dc-store schema 11)

`dc-store` is vendored from DevCouncil
([`src-tauri/vendored/VENDOR.json`](../src-tauri/vendored/VENDOR.json) records
the crate's origin commit; it is deliberately not repeated here, so a re-vendor
cannot leave this record naming a commit that is no longer the vendored one). The schema 11 change was made upstream on DevCouncil's
`feat/workbench-schema-11` branch, corrected on `fix/workbench-schema-11-audit`
(below), and re-vendored with
`node scripts/vendor-crates.mjs --crate=dc-store`, never edited here.

Schema version is **20**. The 11 → 12 rung only adds refinement proposals
(`kind`, and an `acceptance_criteria` lock) and moves the version; the 12 → 13
rung only moves it too, fencing the short request receipts (a retry rebuilds its
response from the event, which a schema 12 host would not do); the 13 → 14 rung
moves it again, because items gain a validated `scope` object in the body (no
table changes) and a host that builds a body without it would erase every
task's scope; the 14 → 15 rung moves it once more, because CI results arrive as
`run_ci_*` attention rows a schema 14 host cannot read (no table changes); the
15 → 16 rung (`workbench/status_merge.sql`) merges the Inbox status into Backlog,
rewriting `inbox` to `backlog` in every task body and stored copy of one without
spending a revision, and leaves `archived` alone; the 16 → 17 rung
(`workbench/queue_outbox.sql`) adds the cross-repository execution queue, the
two-way GitHub issue sync and the durable outbox tables; the 17 → 18 rung only
moves the version, because items gain an optional `owner_account_id` in the body
(no table changes) that a host rewriting bodies without it would erase; the
18 → 19 rung only moves it too, fencing the store-native agent RPCs
(`agent.propose_item`, `agent.update_item`) whose event kinds an older host does
not know; the 19 → 20 rung moves it again, because task scopes gain
`planned_symbols` and `task_scope_appends` gains `planned_symbols_json` (no
workbench table changes) and an older host would reject symbol scopes with
`invalid_scope` or drop them on reads. The archive behaviour below is unchanged by any of them. The
10 → 11 rung (`workbench/items.sql`):

- adds `archived` and `completed_at` to `work_items` as **VIRTUAL** generated
  columns over the body. The original plan said STORED, but SQLite cannot
  `ALTER TABLE … ADD COLUMN` a stored generated column; a virtual one can be
  indexed just the same. `coalesce(…,0)` makes a body written before the field
  existed read as not archived and not completed, so `archived=0` is a total
  predicate from the first migrated read;
- indexes them (`work_items_archive`, `work_items_completed`);
- adds `work_item_links` for task links (see [QUALIFICATION.md](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md));
- **migrates every Done task to archived.** Every reader before schema 11 saw
  completed work in the archive; without this every profile's archive would
  empty itself on upgrade while the Done column doubled — the same work,
  reported two different ways. A reader who wants a Done task back on the
  board restores it, which is a normal action rather than a repair;
- recovers each migrated task's `completed_at` from its history: the time of
  the earliest revision of its *current* Done streak (the first revision after
  the last one whose status was not Done) — that revision's own time, not the
  earliest time in the streak, which a host with a slower clock can put before
  the task was Done — falling back to `updated_at` when there is no such
  history. No revision is spent, so a host holding a pre-upgrade revision
  can still save;
- gives **every other row** the same keys a schema 11 write gives it —
  `archived: false`, `completed_at: null`, an empty `checklist` and no
  `links` — so a reader sees one shape for a task written before the upgrade
  and one written after. Upgrading a real profile showed why: every open task
  otherwise read back with `archived` missing, which the board defaults but an
  agent reading over MCP would have to guess at.

`src-tauri/src/workbench/profile_upgrade_tests.rs` upgrades a copy of a real
profile through the host and checks each of these against the pre-upgrade
file read directly (see its header for how to run it; it refuses the live
profile's path).

The ladder is a hard fence: a host built against an older schema refuses a
newer profile (`schema_unsupported`), and a host refuses one newer than itself.
That is deliberate — a host that builds a task body without `archived` would
silently unarchive every task it saved. Waylode, DevCouncil and Manvi each link
dc-store, so all three must be rebuilt from the same dc-store before any of them
opens a migrated profile: once Manvi's dc-store takes a shared profile to 13, a
Waylode built at 12 refuses it.

`items.put` accepts `archived`, `checklist` and `links`. Each follows the
`locked_fields` rule: a request that **omits** the field keeps the stored
value; only an explicit value changes it. An agent's status move, a merge or
an older code path that does not know the field therefore never unarchives a
task. `completed_at` is the store's alone — set when the task enters Done,
kept while it stays there, cleared when it leaves — and a request naming it is
refused.

`items.list` accepts `archived` (omitted: both sides), `deleted` (read deleted
tasks instead of live ones), `label` (only tasks carrying that label),
`updated_since` (only tasks changed at or after that time) and `order`:
`board` (position), `completed` (most
recently completed first) or `updated` (most recently changed first). Each
order has its own cursor prefix, so a cursor is refused under another order
rather than resuming at a position that means something else.

`items.restore` brings a soft-deleted task back at the next revision, checked
against the revision its deletion produced. Deleting a workspace leaves
already-deleted tasks as their deletion left them, so that revision and the
deleted list's order both hold; a home workspace deleted meanwhile is dropped
on restore. A link the task held survives its target's deletion (shown as
deleted in the brief); a new link must name a live task. A new parent link is
refused when the chain it would make — the parent's ancestors, the parent, the
task and its deepest subtask — holds more than 256 tasks; a parent the task
already has is not checked again, so another task's edit never makes it
unsaveable.

`dcstore --version` reports the `workbench_schema` it opens. Waylode hands
Manvi only a `dcstore` that reports this build's schema (`MANVI_STORE_BINARY`)
and shows any other as needing an update: both 0.2.4 builds answered the same
version, and a schema 10 one on `PATH` refused every workbench request.

## Waylode

[`src/lib/workbench/taskArchive.ts`](../src/lib/workbench/taskArchive.ts) is
still the one module that says what archived means:

| Function | Now |
| --- | --- |
| `isArchived(task)` | `task.archived === true` |
| `archiveAction()` | `{ changes: { archived: true } }` |
| `restoreAction()` | `{ changes: { archived: false } }` — no restore-target picker; a restored task keeps its status |
| `ARCHIVE_RULE` | names the Archive and Restore actions, not a column |
| `refreshPages` | re-reads the dock's loaded pages in place after a write |

`boardPresence` and `offersArchive` are gone: the archive is no longer a
second reading of the Done column, so there is nothing to say about whether
that column is drawn. Every board column reads `archived:false`
(`TaskBoard.svelte`), the header badge is the archive's own server total, and
the dock lists `archived:true` most recently completed first, with a Deleted
view beside it for restoring deleted tasks.
