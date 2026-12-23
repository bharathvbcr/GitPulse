// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("../ipc/invoke", () => ({ invoke }));

import { revealRepository } from "./openInShell";

describe("revealRepository", () => {
  it("asks for the repository root and passes a refusal to the caller", async () => {
    await revealRepository("/repo/a");
    expect(invoke).toHaveBeenCalledExactlyOnceWith("cmd_reveal_repository", { repo: "/repo/a" });
    invoke.mockRejectedValueOnce(new Error("missing"));
    await expect(revealRepository("/repo/a")).rejects.toThrow("missing");
  });
});
