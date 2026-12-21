# Task + lease store v1

**Canonical owner:** DevCouncil — `rust/dc-store/src/schema.rs` owns the DDL. Manvi builds the same crate through a symlink (`Manvi/crates/dc-store`); it does not own it.
**Store location:** `.devcouncil/state.sqlite`, per repository.
**Consumers:** DevCouncil and Manvi (`dc-store`), GitPulse (a vendored copy under `src-tauri/vendored/dc-store`, refreshed by `GitPulse/scripts/vendor-crates.mjs`).

This document describes the tables as *implemented*, not as intended. Where a
consumer's model disagrees with what follows, `schema.rs` wins and the consumer
is wrong.

---

## Why this is a Markdown document and not a JSON Schema

The other two contracts describe values crossing a wire, so a validator can
check them. This one describes a *database* two processes write concurrently.
The properties that matter here — which index provides mutual exclusion,
what a NULL in `expires_at` means, who is allowed to write — are not shapes a
validator can express. Encoding them as a schema would produce something that
passes while the invariant it exists to protect is broken.

---

## Tasks are workbench items (schema 10)

There is no `tasks` table. Until dc-store schema 10 this store kept a task
table of its own, with no command that created a task or moved its status; it
was retired in favour of the one task definition that already existed, the
workbench item (`work_items`, the table GitPulse's board is built on). Opening
an older store archives every legacy row as an item, drops the table and stamps
schema 10, in one transaction, keeping each task's id so leases, gaps, evidence
and runs still name their task. If any step is refused, the store is left at
its old version with its tasks table, which an older reader still understands.
A legacy table with no rows is dropped without creating or upgrading the
workbench profile.

A task is a live `work_items` row whose primary repository is
`this-repo` (`dc_store::workbench::LOCAL_REPOSITORY_ID`) and whose body carries
an optional, validated `scope` object:

| `scope` field | Meaning |
|---|---|
| `planned_files` | paths, or `{path, allowed_change?, reason?}`; `allowed_change` is one of `create`, `modify`, `delete`, `read_only` |
| `planned_symbols` | structured symbol scopes `{file_path, symbol_name, symbol_kind?, allowed_change?, reason?}` |
| `forbidden_changes` | globs the task must not touch |
| `allowed_commands` | commands the task may run |
| `expected_tests` | commands that prove the task |
| `requirement_ids` | requirements the task answers to |
| `acceptance_criterion_ids` | criteria the task must prove |
| `difficulty` | free text, optional |

`items.put` refuses an invalid scope with the code `invalid_scope`: an unknown
key, an `allowed_change` outside the four, a planned path that is absolute, has
a `..` segment, a backslash or a control character, or a list past 1024 entries
or an entry past 4096 bytes. A request that omits `scope` keeps the stored one.

A task is **ready** when its status is `ready`, it is not deleted or archived,
its primary repository is this one, and nobody holds a live lease on it. Whether
it is **blocked** is derived from its blocking gaps on every read; it is not a
status.

## `task_scope_appends`

```sql
CREATE TABLE IF NOT EXISTS task_scope_appends (
    task_id VARCHAR NOT NULL,
    planned_files_json VARCHAR NOT NULL DEFAULT '[]',
    allowed_commands_json VARCHAR NOT NULL DEFAULT '[]',
    expected_tests_json VARCHAR NOT NULL DEFAULT '[]',
    planned_symbols_json VARCHAR NOT NULL DEFAULT '[]',
    PRIMARY KEY (task_id)
);
```

### These columns are not a second copy of scope

The item's `scope.planned_files` is what the *planner* declared before the work
started. `task_scope_appends.planned_files_json` is scope an executor added to
its own task while it worked, by arguing a blocked write through the override
seam.

Both are in scope for the gate. They are stored apart because they answer
different questions, and a single merged list cannot answer the second one at
all: *was this write authorised by the plan, or by the worker's own judgement
about itself?* They are also stored apart so a board that rewrites an item can
neither erase nor widen what an executor appended.

**A consumer that merges these two lists destroys the distinction the
`widened` field on a verdict exists to report.** GitPulse must read them
separately and render a write authorised by appended scope as `widened`, not
as `clean`. See `verdict.schema.json`, `$defs.classification`.

There is deliberately **no** appended counterpart for `requirement_ids`. An
executor may widen its own *file* scope, because which files a change touches is
discovered while making it. Which requirement a task satisfies is not discovered
that way, and a task that could append there could discharge a requirement by
asserting it had.

---

## `task_leases`

```sql
CREATE TABLE IF NOT EXISTS task_leases (
    id VARCHAR NOT NULL,
    task_id VARCHAR NOT NULL,
    owner VARCHAR NOT NULL,
    agent VARCHAR,
    client_id VARCHAR,
    run_id VARCHAR,
    branch VARCHAR,
    lease_token VARCHAR NOT NULL,
    status VARCHAR NOT NULL,
    created_at VARCHAR NOT NULL,
    expires_at VARCHAR,
    released_at VARCHAR,
    worktree_path VARCHAR,
    worktree_id VARCHAR,
    PRIMARY KEY (id)
);

CREATE INDEX IF NOT EXISTS ix_task_leases_task_id ON task_leases (task_id);
CREATE INDEX IF NOT EXISTS ix_task_leases_status ON task_leases (status);
CREATE UNIQUE INDEX IF NOT EXISTS ix_task_leases_worktree
    ON task_leases (worktree_path) WHERE status = 'active' AND worktree_path IS NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS ux_task_leases_active
    ON task_leases (task_id) WHERE status = 'active';
```

### `ux_task_leases_active` is the mutual-exclusion primitive

It is a **partial** unique index: at most one `active` lease per `task_id`,
with no constraint on released or expired rows. Without it, two concurrent
acquires both pass their pre-check and both insert, and two agents hold the
same task.

**Applying the DDL is not evidence that it took.** `CREATE UNIQUE INDEX IF NOT
EXISTS` is a no-op against a database where an index of that name already
exists with a *different* definition — an older non-partial one, say, or one
built before the `WHERE` clause was added. The store therefore verifies the
index in the opened database rather than trusting that its own DDL ran;
`dc-store` exports the name as `EXCLUSION_INDEX` for exactly this.

A consumer that opens `state.sqlite` and intends to rely on lease exclusion
**must run that verification**, not assume it. This is the honesty invariant
applied to storage: a constraint that could not be established must never look
like one that holds.

### Timestamps are strings, and `expires_at` may be NULL

`created_at`, `expires_at` and `released_at` are `VARCHAR`, not SQLite date
types. Compare them as strings only in UTC ISO-8601 form, where lexical
order matches chronological order; parse before comparing anything else.

A NULL `expires_at` means **this lease does not expire**, not "expired" and not
"unknown". A consumer computing "safe to reclaim" from lease expiry must treat
NULL as *never reclaimable on this basis*, and fall back to an explicit
release.

### An unreadable `expires_at` fails closed for its own task

A row whose `expires_at` is not a timestamp is neither live nor expired. It
fails closed for **its own task only**: `ready` leaves the task out and names
it in `unreadable_leases`, `health` answers `degraded: true` with the same list,
and `acquire` refuses it unless `--force` is given, in which case the lease is
retired (`status = 'stale'`, `released_at` stamped, the bad value left in the
row) and the reply carries `retired_unreadable_lease`. Every other task is
served normally. A consumer must not read "no timestamp" as "no expiry".

Lazy expiry is one conditional `UPDATE` naming the expiry that was observed,
so a renewal that lands first wins; `release` and `force` only ever touch a row
that is still `active`, and a `released` row is never rewritten to `stale`.

Fields added to replies are additive: `degraded`, `unreadable_leases`,
`retired_unreadable_lease`, and, on `gaps` / `evidence-list`, a per-row
`evidence_error` / `data_error` beside a fallback value when the stored JSON
text was not provably one value of the expected kind.

---

## Writers, and who may be one

| Process | Access |
|---|---|
| DevCouncil / Manvi (`dc-store`) | read + write |
| **GitPulse** | **read only** |

GitPulse links `dc-store` to *read* leases and planned files. It must never
call `checkout_task`, `write_file`, `apply_patch`, or `graph_ingest`, and must
never acquire or release a lease: those contend with an active agent's writer
lease. A UI process that takes a lease can strand a task when the window
closes.

Migrations are owned by `dc-store`. New columns land in `schema.rs` first.

---

## Workbench profile schema 12: refinement proposals

<!-- BEGIN GENERATED: lease-workbench-schema -->
The workbench profile database (`work_meta.version`, distinct from the
repository lease store above; currently at `WORKBENCH_SCHEMA = 20` in
`rust/dc-store/src/workbench/mod.rs`, `dc-store` schema `12`, `MIN_READER_SCHEMA_VERSION = 30`, host contract `4`) reached schema 12 with refinement proposals.
<!-- END GENERATED: lease-workbench-schema -->
It changes no table. It changes what a host must understand, so it is a hard
fence: a build that knows only schema 11 compares the stored version with `!=`
and refuses a 12 profile with `schema_unsupported`. Upgrade every host that
shares a profile together. `dcstore --version` reports `workbench_schema`.

An enhancement proposal (`work_enhancements.body`) gains `kind`:

| `kind` | Proposes | `fields` names |
|---|---|---|
| `text` (absent before 12) | `title`, `description` | any of `title`, `description` |
| `refine` | acceptance criteria, splits, duplicate links | any of `acceptance_criteria`, `split_into`, `duplicate_of` |

A task's `locked_fields` may now also name `acceptance_criteria`. A `refine`
proposal over a locked `acceptance_criteria` is refused with `field_locked`
at create, claim and accept.

A `refine` proposal uses the ordinary `enhancements.*` methods and keeps their
invariants: it stores the complete source task snapshot (logs removed);
`create` refuses a stale `source_revision` and a locked field; at most one
unexpired pending or running generation exists per profile, whatever the kind;
`dismiss` rejects it and an unclaimed pending proposal expires. It is never
`automatic`, and it cannot be revised or undone.

`enhancements.complete` for a `refine` proposal supplies exactly the requested
parts (an empty array is "nothing to propose") and optional `rationale` and
`grounding` (an object of at most 16 KiB, opaque to the store):

| Part | Value | Bounds |
|---|---|---|
| `acceptance_criteria` | array of strings | at most 32; none repeating another or the task's own; at most 128 on the task after accept |
| `split_into` | array of `{title, description}` | at most 16; title nonblank, at most 300 characters |
| `duplicate_of` | array of `{id, reason}` | at most 16; each id a distinct live task, not this one, sharing a repository with it |

`enhancements.accept` takes `expected_revision` (proposal), `expected_task_revision`,
`fields` (the parts to apply) and, when `split_into` is selected, `split_ids`:
one new, never-used task identifier per proposed split. It adds and never
removes: criteria are appended, `duplicate_of` links are merged into the
task's `links`, and each split becomes a new `backlog` task in the same
repositories carrying a `parent` link to the refined task. The task changes in
one revisioned update (`applied_task_revision`), a stale task revision is
`revision_conflict`, a changed field the proposal was drafted from is
`field_conflict`, and a conflict consumes nothing. The accepted proposal lists
`created_item_ids`.

---

## Workbench profile schema 13: short request receipts

Schema 13 changes no table. A request's receipt (`work_requests.response`) now
keeps only the event `sequence` (marked `"replay":"event"`), and a retry
rebuilds the response from the event it names. A schema 12 host replays a stored
receipt verbatim, so it would answer a retry with a body-less response; it is
therefore a hard fence like 12: a build that knows only schema 12 refuses a 13
profile with `schema_unsupported`. Receipts stored in full by schema 12 keep
replaying as written. Upgrade every host that shares a profile together; the
upgrade runs only on a write, after the `VACUUM INTO` backup
(`<profile>.pre-schema-12.bak`).

---

## Workbench profile schemas 14–17: scopes, CI signals, backlog merge, and cross-repo queue

- **Schema 14 (task scope authority):** No table changes. Stored task items (`work_items`) gain a validated `scope` (`planned files`, `forbidden changes`, `allowed commands`, `expected tests`, `requirement links`), acting as the single authority passed to the gate. Older hosts would strip `scope` when rewriting items and therefore refuse schema 14 profiles with `schema_unsupported`.
- **Schema 15 (CI signal attention rows):** No table changes. `signals.record` writes attention rows of kind `run_ci_passed`, `run_ci_failed`, and `run_ci_cancelled` carrying `body.signal`, judged by branch key rather than revision. Sources are `github`, `gitlab`, `bitbucket` and `ci_local`; the CI auto-fix kinds `ci_autofix_dispatched`, `ci_autofix_skipped` and `ci_autofix_exhausted` are stored as `run_ci_autofix_dispatched`, `run_ci_autofix_skipped` and `run_ci_autofix_exhausted`. Auto-fix retry state lives in the core table `ci_playbook_retries` (below), which every writable open creates without a schema version bump.
- **Schema 16 (Inbox merged into Backlog):** No table changes (`status_merge.sql`). The legacy `inbox` task status is retired and existing `inbox` items migrate to `backlog`. Schema 16 builds refuse `inbox` as an active status.
- **Schema 17 (cross-repo queue, GitHub sync, and durable outbox):** Adds four tables (`queue_outbox.sql`):
  - `work_queue`: multi-repo execution queues (`concurrency_limit` 2..4, `state` in `queued | leased | verifying | passed | failed | cancelled | timed_out`).
  - `work_queue_members`: ordered queue entries (`repository_id`, `git_dir`, `base_oid`, `task_id`, `run_id`, `depends_on`, `lease_held`, `verification_json`) with partial unique indexes `work_queue_member_repo_lease` and `work_queue_member_checkout_lease` enforcing one active lease per repository and checkout (`WHERE lease_held = 1`).
  - `work_issue_sync`: two-way GitHub issue link state keyed per `(repo_slug, issue_number)` and `task_id`.
  - `work_outbox`: opt-in confirmed (`confirmed = 1`) durable delivery ledger keyed by unique `idempotency_key` with `payload_digest`.
  Adds `items.readiness`, `queue.*` (`enqueue`, `acquire`, `member.update`, `verify`, `sweep`, `cancel`, `get`, `list`), `github_sync.*` (`link`, `observe`, `accept`, `dismiss`, `get`, `list`), and `outbox.*` (`preview`, `enqueue`, `claim`, `sweep_restart`, `mark_unknown`, `preflight`, `complete`, `fail`, `cancel`, `get`, `list`) workbench operations. Older schema 16 hosts refuse schema 17 profiles with `schema_unsupported`.

---

## Remaining core tables (`rust/dc-store/src/schema.rs`)

```sql
CREATE TABLE IF NOT EXISTS schema_version (
    id VARCHAR NOT NULL,
    version INTEGER NOT NULL,
    PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS requirements (
    id VARCHAR NOT NULL,
    title VARCHAR NOT NULL,
    description VARCHAR NOT NULL,
    priority VARCHAR NOT NULL,
    source VARCHAR NOT NULL,
    acceptance_criteria_json VARCHAR NOT NULL DEFAULT '[]',
    PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS evidence (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    type VARCHAR NOT NULL,
    task_id VARCHAR,
    requirement_id VARCHAR,
    acceptance_criterion_id VARCHAR,
    data_json VARCHAR NOT NULL
);

CREATE TABLE IF NOT EXISTS gaps (
    id VARCHAR NOT NULL,
    severity VARCHAR NOT NULL,
    gap_type VARCHAR NOT NULL,
    requirement_id VARCHAR,
    task_id VARCHAR,
    description VARCHAR NOT NULL,
    evidence_json VARCHAR NOT NULL DEFAULT '[]',
    recommended_fix VARCHAR NOT NULL,
    blocking BOOLEAN NOT NULL,
    file VARCHAR,
    line INTEGER,
    suggested_command VARCHAR,
    acceptance_criterion_id VARCHAR,
    expected_verification_method VARCHAR,
    stdout_path VARCHAR,
    stderr_path VARCHAR,
    PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS gap_runs (
    task_id VARCHAR NOT NULL,
    run INTEGER NOT NULL,
    PRIMARY KEY (task_id)
);

CREATE TABLE IF NOT EXISTS gap_history (
    task_id VARCHAR NOT NULL,
    gap_id VARCHAR NOT NULL,
    gap_type VARCHAR NOT NULL,
    first_seen_run INTEGER NOT NULL,
    last_seen_run INTEGER NOT NULL,
    occurrences INTEGER NOT NULL,
    resurfaces INTEGER NOT NULL,
    PRIMARY KEY (task_id, gap_id)
);

CREATE TABLE IF NOT EXISTS agent_handoffs (
    id VARCHAR NOT NULL,
    task_id VARCHAR NOT NULL,
    from_agent VARCHAR NOT NULL,
    to_agent VARCHAR NOT NULL,
    run_id VARCHAR NOT NULL,
    manifest_path VARCHAR NOT NULL,
    status VARCHAR NOT NULL,
    created_at VARCHAR NOT NULL,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_agent_handoffs_task_id ON agent_handoffs (task_id);

CREATE TABLE IF NOT EXISTS verification_runs (
    id VARCHAR NOT NULL,
    task_id VARCHAR NOT NULL,
    sandbox VARCHAR NOT NULL,
    environment_json VARCHAR NOT NULL DEFAULT '{}',
    commands_json VARCHAR NOT NULL DEFAULT '[]',
    status VARCHAR NOT NULL,
    started_at VARCHAR NOT NULL,
    finished_at VARCHAR,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_verification_runs_task_id ON verification_runs (task_id);

CREATE TABLE IF NOT EXISTS reviews (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id VARCHAR NOT NULL,
    acceptance_criterion_id VARCHAR NOT NULL,
    subject_hash VARCHAR NOT NULL,
    record_json VARCHAR NOT NULL,
    recorded_at VARCHAR NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_reviews_task_criterion ON reviews (task_id, acceptance_criterion_id);

-- Persistent retry budgets, cooldown timestamps and head-SHA deduplication for
-- the CI supervisor's auto-fix playbooks, so the guards survive restarts.
-- Created by SCHEMA on every writable open; no schema version bump.
CREATE TABLE IF NOT EXISTS ci_playbook_retries (
    history_key TEXT NOT NULL PRIMARY KEY,
    repo_key TEXT NOT NULL,
    branch TEXT NOT NULL,
    playbook_id TEXT NOT NULL,
    check_name TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_triggered_at_secs INTEGER,
    last_head_sha TEXT,
    last_run_id INTEGER,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_ci_playbook_retries_repo ON ci_playbook_retries (repo_key);
```

---

## Workbench tables (schema 17)

```sql
CREATE TABLE work_meta (id INTEGER PRIMARY KEY CHECK(id=1), version INTEGER NOT NULL);

CREATE TABLE work_workspaces (
    id TEXT PRIMARY KEY, revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(json_valid(body)), deleted INTEGER NOT NULL DEFAULT 0,
    position INTEGER GENERATED ALWAYS AS (json_extract(body,'$.position')) STORED,
    archived INTEGER GENERATED ALWAYS AS (json_extract(body,'$.archived')) STORED
);
CREATE INDEX work_workspaces_order ON work_workspaces(deleted,archived,position,id);

CREATE TABLE work_repositories (
    id TEXT PRIMARY KEY, revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    identity_key TEXT GENERATED ALWAYS AS (json_extract(body,'$.identity_key')) STORED UNIQUE
);

CREATE TABLE work_workspace_repositories (
    workspace_id TEXT NOT NULL REFERENCES work_workspaces(id),
    repository_id TEXT NOT NULL REFERENCES work_repositories(id),
    position INTEGER NOT NULL CHECK(position>=0),
    PRIMARY KEY(workspace_id,repository_id)
);
CREATE INDEX work_workspace_repository ON work_workspace_repositories(repository_id,workspace_id);

CREATE TABLE work_items (
    id TEXT PRIMARY KEY, revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(json_valid(body)), deleted INTEGER NOT NULL DEFAULT 0,
    home_workspace_id TEXT REFERENCES work_workspaces(id),
    primary_repository_id TEXT NOT NULL REFERENCES work_repositories(id),
    title TEXT GENERATED ALWAYS AS (json_extract(body,'$.title')) STORED,
    description TEXT GENERATED ALWAYS AS (json_extract(body,'$.description')) STORED,
    status TEXT GENERATED ALWAYS AS (json_extract(body,'$.status')) STORED,
    position INTEGER GENERATED ALWAYS AS (json_extract(body,'$.position')) STORED,
    archived INTEGER GENERATED ALWAYS AS (coalesce(json_extract(body,'$.archived'),0)) VIRTUAL,
    completed_at INTEGER GENERATED ALWAYS AS (coalesce(json_extract(body,'$.completed_at'),0)) VIRTUAL
);
CREATE INDEX work_items_board ON work_items(deleted,status,position,id);
CREATE INDEX work_items_order ON work_items(deleted,position,id);
CREATE INDEX work_items_home ON work_items(home_workspace_id,deleted);
CREATE INDEX work_items_archive ON work_items(deleted,archived,status,position,id);
CREATE INDEX work_items_completed ON work_items(deleted,archived,completed_at,id);
CREATE INDEX work_items_member ON work_items(id,deleted,position);

CREATE TABLE work_item_repositories (
    item_id TEXT NOT NULL REFERENCES work_items(id),
    repository_id TEXT NOT NULL REFERENCES work_repositories(id),
    position INTEGER NOT NULL CHECK(position>=0),
    PRIMARY KEY(item_id,repository_id)
);
CREATE INDEX work_item_repository ON work_item_repositories(repository_id,item_id);

CREATE VIRTUAL TABLE work_items_fts USING fts5(title,description,content='work_items',content_rowid='rowid');

CREATE TABLE work_events (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL,
    entity_id TEXT NOT NULL, revision INTEGER NOT NULL, at INTEGER NOT NULL,
    payload TEXT NOT NULL CHECK(json_valid(payload))
);
CREATE INDEX work_events_entity ON work_events(entity_id,sequence);

CREATE TABLE work_requests (
    id TEXT PRIMARY KEY, method TEXT NOT NULL, input TEXT NOT NULL,
    response TEXT NOT NULL CHECK(json_valid(response)), sequence INTEGER NOT NULL
);

CREATE TABLE work_revisions (
    entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, revision INTEGER NOT NULL,
    body TEXT NOT NULL CHECK(json_valid(body)),
    PRIMARY KEY(entity_type,entity_id,revision)
);

CREATE TABLE work_enhancements (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision>0),
    task_id TEXT NOT NULL REFERENCES work_items(id),
    body TEXT NOT NULL CHECK(json_valid(body)),
    state TEXT GENERATED ALWAYS AS (json_extract(body,'$.state')) STORED,
    created_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.created_at')) STORED,
    expires_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.expires_at')) STORED,
    automatic INTEGER GENERATED ALWAYS AS (json_extract(body,'$.automatic')) STORED
);
CREATE INDEX work_enhancements_task ON work_enhancements(task_id,created_at,id);
CREATE INDEX work_enhancements_order ON work_enhancements(created_at,id);
CREATE INDEX work_enhancements_pending ON work_enhancements(state,expires_at);
CREATE INDEX work_enhancements_quota ON work_enhancements(automatic,created_at);

CREATE TABLE work_automation (
    id TEXT PRIMARY KEY CHECK(id='profile'),
    revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(json_valid(body))
);

CREATE TABLE work_enhancement_queue (
    task_id TEXT PRIMARY KEY REFERENCES work_items(id),
    not_before_ms INTEGER NOT NULL CHECK(not_before_ms>=0 AND not_before_ms<=9007199254740990),
    enqueued_request_id TEXT NOT NULL
);
CREATE INDEX work_enhancement_queue_due ON work_enhancement_queue(not_before_ms,task_id);

CREATE TABLE work_runs (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    task_id TEXT GENERATED ALWAYS AS (json_extract(body,'$.task_id')) STORED REFERENCES work_items(id),
    repository_id TEXT GENERATED ALWAYS AS (json_extract(body,'$.repository_id')) STORED REFERENCES work_repositories(id),
    state TEXT GENERATED ALWAYS AS (json_extract(body,'$.state')) STORED,
    created_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.created_at')) STORED,
    expires_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.expires_at')) STORED,
    session_id TEXT GENERATED ALWAYS AS (json_extract(body,'$.session_id')) STORED
);
CREATE INDEX work_runs_order ON work_runs(created_at,id);
CREATE INDEX work_runs_task ON work_runs(task_id,created_at,id);
CREATE INDEX work_runs_repository ON work_runs(repository_id,state,expires_at);
CREATE INDEX work_runs_state ON work_runs(state,expires_at);
CREATE UNIQUE INDEX work_runs_session ON work_runs(session_id) WHERE session_id IS NOT NULL;

CREATE TABLE work_run_inputs (
    run_id TEXT PRIMARY KEY REFERENCES work_runs(id),
    brief TEXT NOT NULL CHECK(json_valid(brief))
);

CREATE TABLE work_attention (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision>0),
    source_sequence INTEGER NOT NULL UNIQUE REFERENCES work_events(sequence),
    task_id TEXT NOT NULL REFERENCES work_items(id),
    body TEXT NOT NULL CHECK(json_valid(body)),
    read_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.read_at')) STORED,
    dismissed_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.dismissed_at')) STORED,
    snoozed_until INTEGER GENERATED ALWAYS AS (json_extract(body,'$.snoozed_until')) STORED
);
CREATE INDEX work_attention_order ON work_attention(source_sequence DESC);
CREATE INDEX work_attention_task ON work_attention(task_id,source_sequence DESC);
CREATE INDEX work_attention_unread ON work_attention(read_at,dismissed_at,source_sequence DESC);
CREATE INDEX work_attention_visible ON work_attention(dismissed_at,source_sequence DESC);
CREATE INDEX work_attention_delivery_time ON work_attention(json_extract(body,'$.created_at'),source_sequence);

CREATE TABLE work_notification_settings (
    id TEXT PRIMARY KEY CHECK(id='profile'),
    revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(json_valid(body))
);

CREATE TABLE work_notification_deliveries (
    id TEXT PRIMARY KEY REFERENCES work_attention(id),
    revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    activated_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.activated_at')) STORED,
    acknowledged_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.acknowledged_at')) STORED
);
CREATE INDEX work_notification_activations ON work_notification_deliveries(acknowledged_at,activated_at,id);

CREATE TABLE work_decisions (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    run_id TEXT GENERATED ALWAYS AS (json_extract(body,'$.run_id')) STORED REFERENCES work_runs(id),
    state TEXT GENERATED ALWAYS AS (json_extract(body,'$.state')) STORED,
    created_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.created_at')) STORED,
    CHECK(json_extract(body,'$.id')=id AND json_extract(body,'$.revision')=revision)
);
CREATE INDEX work_decisions_run_state ON work_decisions(run_id,state,created_at,id);
CREATE UNIQUE INDEX work_decisions_provider_request ON work_decisions(
    run_id,json_extract(body,'$.provider_thread_id'),json_extract(body,'$.provider_turn_id'),json_extract(body,'$.protocol_request_id')
);

CREATE TABLE work_item_links (
    item_id TEXT NOT NULL REFERENCES work_items(id),
    kind TEXT NOT NULL CHECK(kind IN ('parent','blocks','related','duplicate_of')),
    target_id TEXT NOT NULL REFERENCES work_items(id),
    position INTEGER NOT NULL CHECK(position>=0),
    PRIMARY KEY(item_id,kind,target_id)
);
CREATE INDEX work_item_links_target ON work_item_links(target_id,kind,item_id);

CREATE TABLE IF NOT EXISTS work_queue (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    state TEXT GENERATED ALWAYS AS (json_extract(body,'$.state')) STORED,
    concurrency_limit INTEGER GENERATED ALWAYS AS (json_extract(body,'$.concurrency_limit')) STORED,
    created_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.created_at')) STORED,
    CHECK(json_extract(body,'$.id') = id AND json_extract(body,'$.revision') = revision),
    CHECK(concurrency_limit BETWEEN 2 AND 4),
    CHECK(state IN ('queued','leased','verifying','passed','failed','cancelled','timed_out'))
);
CREATE INDEX IF NOT EXISTS work_queue_state_order ON work_queue(state, created_at, id);

CREATE TABLE IF NOT EXISTS work_queue_members (
    queue_id TEXT NOT NULL REFERENCES work_queue(id),
    member_id TEXT NOT NULL,
    repository_id TEXT NOT NULL REFERENCES work_repositories(id),
    git_dir TEXT NOT NULL,
    base_oid TEXT NOT NULL,
    task_id TEXT REFERENCES work_items(id),
    run_id TEXT REFERENCES work_runs(id),
    position INTEGER NOT NULL CHECK(position >= 0),
    state TEXT NOT NULL CHECK(state IN ('queued','leased','running','verifying','passed','failed','blocked','cancelled','timed_out')),
    lease_held INTEGER NOT NULL DEFAULT 0 CHECK(lease_held IN (0,1)),
    depends_on TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(depends_on)),
    started_at INTEGER,
    active_seconds INTEGER NOT NULL DEFAULT 0 CHECK(active_seconds >= 0),
    last_active_at INTEGER,
    verification_json TEXT CHECK(verification_json IS NULL OR json_valid(verification_json)),
    PRIMARY KEY (queue_id, member_id)
);
CREATE INDEX IF NOT EXISTS work_queue_members_order ON work_queue_members(queue_id, position, repository_id, member_id);
CREATE INDEX IF NOT EXISTS work_queue_members_repo ON work_queue_members(repository_id, lease_held);
CREATE UNIQUE INDEX IF NOT EXISTS work_queue_member_repo_lease ON work_queue_members(repository_id) WHERE lease_held = 1;
CREATE UNIQUE INDEX IF NOT EXISTS work_queue_member_checkout_lease ON work_queue_members(git_dir) WHERE lease_held = 1;

CREATE TABLE IF NOT EXISTS work_issue_sync (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    task_id TEXT UNIQUE REFERENCES work_items(id),
    repo_slug TEXT GENERATED ALWAYS AS (json_extract(body,'$.repo_slug')) STORED,
    issue_number INTEGER GENERATED ALWAYS AS (json_extract(body,'$.issue_number')) STORED,
    CHECK(json_extract(body,'$.id') = id AND json_extract(body,'$.revision') = revision),
    CHECK(issue_number > 0)
);
CREATE UNIQUE INDEX IF NOT EXISTS work_issue_sync_issue ON work_issue_sync(repo_slug, issue_number);
CREATE INDEX IF NOT EXISTS work_issue_sync_task ON work_issue_sync(task_id);

CREATE TABLE IF NOT EXISTS work_outbox (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    sync_id TEXT REFERENCES work_issue_sync(id),
    task_id TEXT REFERENCES work_items(id),
    op TEXT GENERATED ALWAYS AS (json_extract(body,'$.op')) STORED,
    state TEXT GENERATED ALWAYS AS (json_extract(body,'$.state')) STORED,
    idempotency_key TEXT NOT NULL UNIQUE,
    payload_digest TEXT NOT NULL,
    confirmed INTEGER NOT NULL CHECK(confirmed = 1),
    created_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.created_at')) STORED,
    next_attempt_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.next_attempt_at')) STORED,
    CHECK(json_extract(body,'$.id') = id AND json_extract(body,'$.revision') = revision),
    CHECK(op IN ('create_issue','update_issue')),
    CHECK(state IN ('pending','delivering','outcome_unknown','conflict','delivered','failed','cancelled'))
);
CREATE INDEX IF NOT EXISTS work_outbox_state_due ON work_outbox(state, next_attempt_at, created_at, id);
CREATE INDEX IF NOT EXISTS work_outbox_task ON work_outbox(task_id, state);
```
