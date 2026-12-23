// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import { loadTerminalIncidents, watchTerminalIncidents } from "./terminalIncidents";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("../platform", async (importOriginal) => ({ ...(await importOriginal<typeof import("../platform")>()), isTauri: vi.fn(() => true) }));

const row = (id: string) => ({ id, signal: "Terminated: 15", at_ms: 5, session_ids: ["t1"], sender: null, sender_note: "none" });

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  vi.mocked(listen).mockReset();
  vi.mocked(isTauri).mockReturnValue(true);
});

describe("terminal incident reads", () => {
  it("drops rows that are not incidents", async () => {
    vi.mocked(invoke).mockResolvedValueOnce([row("a"), { id: 3 }, null, row("b")]);
    await expect(loadTerminalIncidents()).resolves.toEqual([row("a"), row("b")]);
    expect(vi.mocked(invoke).mock.calls[0]?.[0]).toBe("cmd_terminal_incidents");
  });

  it("delivers only readable live incidents and hands back the unlisten", async () => {
    const unlisten = vi.fn();
    let emit: (payload: unknown) => void = () => {};
    vi.mocked(listen).mockImplementation(async (_event, handler) => {
      emit = (payload) => (handler as (e: { payload: unknown }) => void)({ payload });
      return unlisten;
    });
    const seen: string[] = [];
    await expect(watchTerminalIncidents((incident) => seen.push(incident.id))).resolves.toBe(unlisten);
    expect(listen).toHaveBeenCalledWith("terminal-incident", expect.any(Function));
    emit({ nonsense: true });
    emit(row("live"));
    expect(seen).toEqual(["live"]);
  });

  it("subscribes to nothing outside the app", async () => {
    vi.mocked(isTauri).mockReturnValue(false);
    const release = await watchTerminalIncidents(() => {});
    release();
    expect(listen).not.toHaveBeenCalled();
  });
});
