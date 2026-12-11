import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  deleteRoutine,
  describeSchedule,
  formatUnixTimestamp,
  getRoutinesStatus,
  installRoutineService,
  listRoutines,
  putRoutine,
  runRoutineNow,
  startRoutineService,
  stopRoutineService,
} from "./routines";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

describe("workbench/routines client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("dispatches all routines.* host requests via cmd_workbench_request", async () => {
    invokeMock.mockResolvedValueOnce(JSON.stringify({ repo_path: "/srv/app", routines: [], runs: [] }));
    const listed = await listRoutines("/srv/app", true, 10);
    expect(listed.repo_path).toBe("/srv/app");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "routines.list",
      input: JSON.stringify({ include_runs: true, run_limit: 10, repo_path: "/srv/app" }),
    });

    invokeMock.mockResolvedValueOnce(JSON.stringify({ id: "r1", name: "Nightly", repo_path: "/srv/app" }));
    await putRoutine({
      id: "r1",
      name: "Nightly",
      repo_path: "/srv/app",
      schedule_kind: "cron",
      cron_expr: "@daily",
      prompt: "Run tests",
      provider: "claude",
      worktree: true,
      enabled: true,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "routines.put",
      input: expect.stringContaining('"id":"r1"'),
    });

    invokeMock.mockResolvedValueOnce(JSON.stringify({ id: "run1", status: "succeeded" }));
    const run = await runRoutineNow("r1", "/srv/app");
    expect(run.status).toBe("succeeded");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "routines.run_now",
      input: JSON.stringify({ id: "r1", repo_path: "/srv/app" }),
    });

    invokeMock.mockResolvedValueOnce(JSON.stringify({ ok: true, deleted: true, id: "r1" }));
    expect(await deleteRoutine("r1", "/srv/app")).toBe(true);

    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        repo_path: "/srv/app",
        service: { platform: "macos", manager: "launchd", installed: true, running: true, lock_held: true },
        routine_count: 1,
        enabled_count: 1,
        active_runs: 0,
        recent_runs: [],
      }),
    );
    const st = await getRoutinesStatus("/srv/app");
    expect(st.service.manager).toBe("launchd");

    for (const [fn, method] of [
      [installRoutineService, "routines.service.install"],
      [startRoutineService, "routines.service.start"],
      [stopRoutineService, "routines.service.stop"],
    ] as const) {
      invokeMock.mockResolvedValueOnce(
        JSON.stringify({ ok: true, service: { platform: "linux", manager: "systemd-user", installed: true, running: method !== "routines.service.stop", lock_held: false } }),
      );
      await fn();
      expect(invokeMock).toHaveBeenLastCalledWith("cmd_workbench_request", { method, input: "{}" });
    }
  });

  it("formats schedule descriptions and timestamps", () => {
    expect(describeSchedule({ schedule_kind: "cron", cron_expr: "@weekdays" })).toContain("Weekdays");
    expect(describeSchedule({ schedule_kind: "github_pr", cron_expr: "@daily" })).toContain("GitHub pull request");
    expect(formatUnixTimestamp(null)).toBe("Not scheduled");
    expect(formatUnixTimestamp(1767603600)).not.toBe("Not scheduled");
  });
});
