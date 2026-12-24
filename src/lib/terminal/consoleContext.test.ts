// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { getConsoleContext, previewConsolePolicy } from "./consoleContext";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

beforeEach(() => { vi.mocked(invoke).mockReset(); });

describe("console context and policy preview", () => {
  it("asks nothing without a repository or a command", async () => {
    await expect(getConsoleContext("  ")).resolves.toBeNull();
    await expect(previewConsolePolicy("", ["status"])).resolves.toBeNull();
    await expect(previewConsolePolicy("/repo", [])).resolves.toBeNull();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("returns what the host says for the repository and arguments", async () => {
    const context = { branch: "main" };
    const verdict = { decision: "allow" };
    vi.mocked(invoke).mockResolvedValueOnce(context).mockResolvedValueOnce(verdict);
    await expect(getConsoleContext("/repo")).resolves.toBe(context);
    await expect(previewConsolePolicy("/repo", ["push", "-f"])).resolves.toBe(verdict);
    expect(vi.mocked(invoke).mock.calls.map((call) => call.slice(0, 2))).toEqual([
      ["cmd_terminal_console_context", { repoPath: "/repo" }],
      ["cmd_terminal_policy_preview", { repoPath: "/repo", args: ["push", "-f"] }],
    ]);
  });

  it("degrades to null when the host refuses", async () => {
    vi.mocked(invoke).mockImplementation(async () => { throw new Error("no manvi"); });
    await expect(getConsoleContext("/repo")).resolves.toBeNull();
    await expect(previewConsolePolicy("/repo", ["push"])).resolves.toBeNull();
  });
});
