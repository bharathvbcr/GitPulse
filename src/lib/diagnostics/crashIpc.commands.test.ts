// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { crashDeps } from "./crashIpc";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

beforeEach(() => { vi.mocked(invoke).mockReset(); });

describe("crash dialog backend effects", () => {
  const args = { id: "report-1" } as never;
  it.each([
    ["cmd_crash_report_pending", () => crashDeps.pending(), undefined],
    ["cmd_crash_report_resolve", () => crashDeps.resolve(args), args],
    ["cmd_crash_report_preflight", () => crashDeps.preflight(args), args],
    ["cmd_crash_report_post", () => crashDeps.post(args), args],
    ["cmd_crash_report_comment", () => crashDeps.comment(args), args],
    ["cmd_crash_report_bundle", () => crashDeps.bundle(args), args],
    ["cmd_crash_safe_mode_status", () => crashDeps.safeMode(), undefined],
    ["cmd_crash_safe_mode_clear", () => crashDeps.clearSafeMode(), undefined],
  ] as const)("%s carries its arguments, returns the answer and surfaces a failure", async (command, call, expected) => {
    const answer = { from: command };
    vi.mocked(invoke).mockResolvedValueOnce(answer);
    await expect(call()).resolves.toBe(answer);
    expect(vi.mocked(invoke).mock.calls[0]?.[0]).toBe(command);
    expect(vi.mocked(invoke).mock.calls[0]?.[1]).toEqual(expected);
    vi.mocked(invoke).mockRejectedValueOnce("backend gone");
    await expect(call()).rejects.toThrow("backend gone");
  });
});
