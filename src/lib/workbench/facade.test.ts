import { describe, expect, it, vi } from "vitest";

const listAllLiveRuns = vi.hoisted(() => vi.fn(async () => [{ id: "run-1" }]));
const openTaskForRun = vi.hoisted(() => vi.fn(async () => true));

vi.mock("./client", () => ({ listAllLiveRuns }));
vi.mock("./taskOpen", () => ({ openTaskForRun }));

import { listAllLiveRunsLazy, openTaskForRunLazy } from "./facade";

describe("workbench facade", () => {
  it("lazily delegates listAllLiveRunsLazy and openTaskForRunLazy", async () => {
    const runs = await listAllLiveRunsLazy();
    expect(runs).toEqual([{ id: "run-1" }]);
    expect(listAllLiveRuns).toHaveBeenCalledTimes(1);

    const opened = await openTaskForRunLazy("run-1");
    expect(opened).toBe(true);
    expect(openTaskForRun).toHaveBeenCalledWith("run-1");
  });
});
