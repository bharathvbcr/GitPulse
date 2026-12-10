import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import { deleteRoutine, listRoutines, runRoutineOnce, saveRoutine } from "./routines";

describe("routines client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("lists saved routines through cmd_workbench_request", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [
          {
            id: "nightly-audit",
            name: "Nightly Audit",
            prompt: "Inspect recent commits",
            repository: "/tmp/repo",
            provider: "claude",
            model: "claude-sonnet-4-6",
            branch_target: "main",
            revision: 1,
            created_at: 100,
            updated_at: 100,
            last_run: null,
          },
        ],
      }),
    );

    const items = await listRoutines();
    expect(items).toHaveLength(1);
    expect(items[0]?.id).toBe("nightly-audit");
    expect(invokeMock).toHaveBeenCalledWith("cmd_workbench_request", {
      method: "routines.list",
      input: "{}",
    });
  });

  it("saves, runs once, and deletes a routine template", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        item: {
          id: "nightly-audit",
          name: "Nightly Audit",
          prompt: "Inspect recent commits",
          repository: "/tmp/repo",
          provider: "codex",
          model: null,
          branch_target: "main",
          revision: 1,
          created_at: 100,
          updated_at: 100,
          last_run: null,
        },
      }),
    );

    const saved = await saveRoutine({
      id: "nightly-audit",
      name: "Nightly Audit",
      prompt: "Inspect recent commits",
      repository: "/tmp/repo",
      provider: "codex",
      branch_target: "main",
    });
    expect(saved.provider).toBe("codex");

    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        result: {
          routine_id: "nightly-audit",
          routine_run_id: "rhist-1",
          task_id: "rtask-1",
          run_id: "rrun-1",
          branch: "gitpulse/routine-nightly-audit-rrun1",
          worktree_path: "/tmp/repo/.gitpulse/worktrees/routine-nightly-audit-rrun1",
          state: "running",
          exit_code: null,
          error: null,
        },
      }),
    );
    const run = await runRoutineOnce("nightly-audit");
    expect(run.branch).toMatch(/^gitpulse\//);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "routines.run",
      input: JSON.stringify({ id: "nightly-audit", wait: false }),
    });

    invokeMock.mockResolvedValueOnce(JSON.stringify({ ok: true, id: "nightly-audit" }));
    await deleteRoutine("nightly-audit");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "routines.delete",
      input: JSON.stringify({ id: "nightly-audit" }),
    });
  });
});
