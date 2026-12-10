-- Schema 18: recurring workbench routines (`work_routines`), routine run
-- history with GitHub event deduplication (`work_routine_runs`), and routine
-- outcome signals (`run_routine_completed`, `run_routine_failed`,
-- `run_routine_skipped`). Older hosts do not know these tables or signal kinds
-- and must refuse this profile.

CREATE TABLE IF NOT EXISTS work_routines (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    deleted INTEGER NOT NULL DEFAULT 0,
    repository_id TEXT NOT NULL REFERENCES work_repositories(id),
    enabled INTEGER GENERATED ALWAYS AS (CASE WHEN json_extract(body,'$.enabled') THEN 1 ELSE 0 END) STORED,
    trigger_kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.trigger_kind')) STORED,
    next_run_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.next_run_at')) STORED,
    CHECK(json_extract(body,'$.id') = id AND json_extract(body,'$.revision') = revision),
    CHECK(trigger_kind IN ('schedule','github_pr','github_ci_failure'))
);
CREATE INDEX IF NOT EXISTS work_routines_due ON work_routines(deleted, enabled, trigger_kind, next_run_at, id);
CREATE INDEX IF NOT EXISTS work_routines_repo ON work_routines(repository_id, deleted, id);

CREATE TABLE IF NOT EXISTS work_routine_runs (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    routine_id TEXT NOT NULL REFERENCES work_routines(id),
    repository_id TEXT NOT NULL REFERENCES work_repositories(id),
    task_id TEXT REFERENCES work_items(id),
    run_id TEXT REFERENCES work_runs(id),
    event_key TEXT,
    status TEXT GENERATED ALWAYS AS (json_extract(body,'$.status')) STORED,
    started_at INTEGER GENERATED ALWAYS AS (json_extract(body,'$.started_at')) STORED,
    CHECK(json_extract(body,'$.id') = id AND json_extract(body,'$.revision') = revision),
    CHECK(status IN ('queued','running','completed','failed','skipped'))
);
CREATE INDEX IF NOT EXISTS work_routine_runs_routine ON work_routine_runs(routine_id, started_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS work_routine_runs_repo ON work_routine_runs(repository_id, started_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS work_routine_runs_run ON work_routine_runs(run_id) WHERE run_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS work_routine_runs_dedup
    ON work_routine_runs(routine_id, repository_id, event_key)
    WHERE event_key IS NOT NULL;

UPDATE work_meta SET version = 18 WHERE id = 1;
