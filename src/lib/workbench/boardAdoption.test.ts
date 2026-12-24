// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { boardNotBroughtOver, onceBroughtOver } from "./boardAdoption";
import { WorkbenchError } from "./client";

const copying = () => new WorkbenchError("board_adopting", "being brought over");

describe("bringing over an earlier board", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it("asks again until the copy is done, and says once that it waits", async () => {
    const read = vi.fn().mockRejectedValueOnce(copying())
      // Registering a repository passes the host's own object on.
      .mockRejectedValueOnce({ code: "board_adopting", message: "being brought over" }).mockResolvedValue("tasks");
    const waiting = vi.fn();
    const result = onceBroughtOver(read, () => true, waiting);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(await result).toBe("tasks");
    expect(read).toHaveBeenCalledTimes(3);
    expect(waiting.mock.calls).toEqual([[true], [false]]);
  });

  it("passes a failed copy on at once and tells it from other errors", async () => {
    const failed = new WorkbenchError("board_not_adopted", "could not be brought over");
    const read = vi.fn().mockRejectedValue(failed), waiting = vi.fn();
    await expect(onceBroughtOver(read, () => true, waiting)).rejects.toBe(failed);
    expect(read).toHaveBeenCalledTimes(1);
    expect(waiting).not.toHaveBeenCalled();
    expect(boardNotBroughtOver(failed)).toBe(true);
    expect(boardNotBroughtOver(copying())).toBe(false);
  });

  it("stops asking when another board was opened meanwhile", async () => {
    let wanted = true;
    const read = vi.fn().mockRejectedValue(copying());
    const result = onceBroughtOver(read, () => wanted, () => {});
    const refused = expect(result).rejects.toMatchObject({ code: "board_adopting" });
    await vi.advanceTimersByTimeAsync(500);
    wanted = false;
    await vi.advanceTimersByTimeAsync(5_000);
    await refused;
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("is what the board starts with, in words and with a retry", () => {
    const board = readFileSync(new URL("../components/TaskBoard.svelte", import.meta.url), "utf8");
    expect(board).toContain("Bringing over your tasks");
    expect(board).toMatch(/onceBroughtOver\(/);
    expect(board).toMatch(/if \(notBroughtOver\)[^;]*retryBringingOver\(\)/);
  });
});
