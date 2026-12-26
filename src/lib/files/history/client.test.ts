// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../../ipc/invoke", () => ({ invoke: host.invoke }));

import { getFileHistory } from "./client";

describe("getFileHistory", () => {
  beforeEach(() => void host.invoke.mockReset());

  it("starts at HEAD with the backend's page size when nothing is asked", async () => {
    const page = { entries: [], has_more: false };
    host.invoke.mockResolvedValue(page);
    await expect(getFileHistory("/repo", "src/a b.ts")).resolves.toBe(page);
    expect(host.invoke).toHaveBeenCalledWith("cmd_get_file_history", {
      repoPath: "/repo", filePath: "src/a b.ts", revision: null, limit: null, skip: null,
    });
  });

  it("passes the revision and the place in the list, zero included", async () => {
    host.invoke.mockResolvedValue({ entries: [], has_more: false });
    await getFileHistory("/repo", "a.ts", { revision: "abc", limit: 20, skip: 0 });
    expect(host.invoke).toHaveBeenCalledWith("cmd_get_file_history", {
      repoPath: "/repo", filePath: "a.ts", revision: "abc", limit: 20, skip: 0,
    });
  });

  it("lets a failed read fail, so it cannot pass for a file with no history", async () => {
    host.invoke.mockRejectedValue(new Error("File history unavailable"));
    await expect(getFileHistory("/repo", "a.ts")).rejects.toThrow("File history unavailable");
  });
});
