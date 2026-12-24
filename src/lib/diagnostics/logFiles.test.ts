// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { forwardFrontendLogs, MAX_FORWARD_BATCH, readLogFiles, revealLogFolder, setDetailedLogging, type FrontendLogEntry } from "./logFiles";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

beforeEach(() => { vi.mocked(invoke).mockReset(); });

const sent = () => vi.mocked(invoke).mock.calls[0]?.slice(0, 2);

describe("durable log commands", () => {
  it("reads the log directory report", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ dir: "/logs" });
    await expect(readLogFiles()).resolves.toEqual({ dir: "/logs" });
    expect(vi.mocked(invoke).mock.calls[0]?.[0]).toBe("cmd_diagnostic_log_files");
  });

  it("forwards at most one batch", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ accepted: MAX_FORWARD_BATCH, dropped: 0 });
    const entries: FrontendLogEntry[] = Array.from({ length: MAX_FORWARD_BATCH + 5 }, (_, i) => ({ level: "info", source: "ui", message: `m${i}`, at_ms: i }));
    await expect(forwardFrontendLogs(entries)).resolves.toEqual({ accepted: MAX_FORWARD_BATCH, dropped: 0 });
    expect(sent()).toEqual(["cmd_diagnostic_log_forward", { entries: entries.slice(0, MAX_FORWARD_BATCH) }]);
  });

  it("switches detailed logging and answers the new state", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(true);
    await expect(setDetailedLogging(true)).resolves.toBe(true);
    expect(sent()).toEqual(["cmd_diagnostic_set_detailed", { enabled: true }]);
  });

  it("reveals the folder and reports a failure to open it", async () => {
    vi.mocked(invoke).mockRejectedValueOnce("no file manager");
    await expect(revealLogFolder()).rejects.toThrow("no file manager");
    expect(vi.mocked(invoke).mock.calls[0]?.[0]).toBe("cmd_diagnostic_reveal_logs");
  });
});
