import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  decodeRoutine,
  decodeRoutineRun,
  deleteRoutine,
  getRoutinesStatus,
  listRoutineRuns,
  listRoutines,
  putRoutine,
  runRoutineNow,
  type Routine,
  type RoutineRun,
} from "./client";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);

const sampleRoutine: Routine = {
  id: "rt-morning",
  revision: 1,
  updated_at: 1700000000,
  name: "Morning triage",
  repository_id: "repo-1",
  repo_path: "/tmp/demo",
  prompt: "Review open pull requests and check CI failures.",
  provider: "codex",
  permission_mode: "auto_review",
  trigger_kind: "schedule",
  schedule_preset: "weekdays",
  cron_expr: null,
  github_base_branch: null,
  github_author: null,
  github_labels: [],
  catch_up: true,
  enabled: true,
  next_run_at: 1700032400,
  last_run_at: null,
  last_status: null,
  last_reason: null,
  created_at: 1700000000,
};

const sampleRun: RoutineRun = {
  id: "rr-1",
  revision: 2,
  updated_at: 1700000100,
  routine_id: "rt-morning",
  repository_id: "repo-1",
  task_id: "task-10",
  run_id: "run-10",
  event_key: null,
  trigger_source: "schedule",
  event_id: null,
  status: "completed",
  reason: "Managed routine run completed cleanly.",
  scheduled_for: 1700000000,
  skipped_intervals: 2,
  started_at: 1700000005,
  finished_at: 1700000100,
};

beforeEach(() => native.mockReset());

describe("workbench routine client", () => {
  it("decodes valid schedule and GitHub routines", () => {
    expect(decodeRoutine(sampleRoutine)).toEqual(sampleRoutine);
    const prRoutine = decodeRoutine({
      ...sampleRoutine,
      id: "rt-pr",
      trigger_kind: "github_pr",
      schedule_preset: null,
      github_base_branch: "main",
      github_author: "octocat",
      github_labels: ["triage", "needs-review"],
      catch_up: false,
    });
    expect(prRoutine.trigger_kind).toBe("github_pr");
    expect(prRoutine.github_labels).toEqual(["triage", "needs-review"]);
  });

  it("refuses bypass permission mode and unknown trigger kinds", () => {
    expect(() => decodeRoutine({ ...sampleRoutine, permission_mode: "bypass" })).toThrow();
    expect(() => decodeRoutine({ ...sampleRoutine, trigger_kind: "webhook" })).toThrow();
    expect(() => decodeRoutine({ ...sampleRoutine, provider: "unknown" })).toThrow();
  });

  it("decodes routine run history rows and refuses malformed statuses", () => {
    expect(decodeRoutineRun(sampleRun)).toEqual(sampleRun);
    expect(() => decodeRoutineRun({ ...sampleRun, status: "auto_merged" })).toThrow();
    expect(() => decodeRoutineRun({ ...sampleRun, trigger_source: "webhook" })).toThrow();
  });

  it("lists, puts, deletes, runs now, and reads host status over cmd_workbench_request", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, items: [sampleRoutine], total: 1, shown: 1, has_more: false, next_cursor: null }),
    );
    const listed = await listRoutines("repo-1");
    expect(listed.items).toEqual([sampleRoutine]);
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "routines.list",
      input: '{"limit":100,"repository_id":"repo-1"}',
    });

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: sampleRoutine }));
    const saved = await putRoutine({
      id: sampleRoutine.id,
      request_id: "req-1",
      expected_revision: 0,
      name: sampleRoutine.name,
      repository_id: sampleRoutine.repository_id,
      repo_path: sampleRoutine.repo_path,
      prompt: sampleRoutine.prompt,
      provider: sampleRoutine.provider,
      permission_mode: sampleRoutine.permission_mode,
      trigger_kind: sampleRoutine.trigger_kind,
      schedule_preset: sampleRoutine.schedule_preset,
      cron_expr: null,
      github_base_branch: null,
      github_author: null,
      github_labels: [],
      catch_up: true,
      enabled: true,
    });
    expect(saved.id).toBe("rt-morning");

    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, items: [sampleRun], total: 1, shown: 1, has_more: false, next_cursor: null }),
    );
    const history = await listRoutineRuns("rt-morning", 20);
    expect(history.items).toEqual([sampleRun]);

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { ...sampleRun, trigger_source: "manual", status: "running" } }));
    const started = await runRoutineNow("rt-morning");
    expect(started.trigger_source).toBe("manual");
    expect(started.status).toBe("running");

    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [
          {
            id: "rt-morning",
            trusted: true,
            trust_reason: "",
            provider_backoff_ms: 0,
            provider_in_flight: 1,
            provider_cap: 2,
          },
        ],
      }),
    );
    const status = await getRoutinesStatus();
    expect(status[0]).toMatchObject({ id: "rt-morning", trusted: true, provider_cap: 2 });

    native.mockResolvedValueOnce(JSON.stringify({ ok: true }));
    await deleteRoutine("rt-morning", 1);
    expect(native).toHaveBeenLastCalledWith(
      "cmd_workbench_request",
      expect.objectContaining({ method: "routines.delete" }),
    );
  });
});
