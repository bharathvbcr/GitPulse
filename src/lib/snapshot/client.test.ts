import { describe, expect, it, vi } from "vitest";
import { createSnapshotClient } from "./client";

describe("snapshotClient", () => {
  it("calls each command by its registered name with camelCase arguments", async () => {
    const calls: Array<[string, unknown]> = [];
    const invokeFn = vi.fn(async (command: string, args?: Record<string, unknown>) => {
      calls.push([command, args]);
      return null as never;
    });
    const client = createSnapshotClient(invokeFn);
    await client.pickBundle();
    await client.exportLane("/r", "lane", "main", "/o.bundle");
    await client.importBundle("/r", "/b.bundle");
    await client.list("/r");
    await client.review("/r", "id-1");
    await client.accept("/r", "id-1", "feature");
    await client.reject("/r", "id-1");
    expect(calls).toEqual([
      ["cmd_snapshot_pick_bundle", undefined],
      ["cmd_snapshot_export", { repoPath: "/r", lane: "lane", base: "main", outputPath: "/o.bundle" }],
      ["cmd_snapshot_import", { repoPath: "/r", bundlePath: "/b.bundle" }],
      ["cmd_snapshot_list", { repoPath: "/r" }],
      ["cmd_snapshot_review", { repoPath: "/r", id: "id-1" }],
      ["cmd_snapshot_accept", { repoPath: "/r", id: "id-1", branch: "feature" }],
      ["cmd_snapshot_reject", { repoPath: "/r", id: "id-1" }],
    ]);
  });
});
