// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { createPulseStore, DEFAULT_PULSE_WINDOW } from "./pulseStore";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function host(saveFails = false) {
  vi.mocked(invoke).mockImplementation(async (cmd: string) => {
    if (cmd === "cmd_get_pulse_report") return { total_commits_scanned: 7 };
    if (cmd === "cmd_get_knowledge_report") return { bus_factor: 2, half_life_days: 30 };
    if (cmd === "cmd_get_dora_report") return {};
    if (cmd === "cmd_get_pulse_snapshots") return [{ day: "2026-01-01" }];
    if (cmd === "cmd_record_pulse_snapshot" && saveFails) throw new Error("disk full");
    return undefined;
  });
}
const callsTo = (command: string) => vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === command).map(([, args]) => args);

afterEach(() => { vi.useRealTimers(); });
beforeEach(() => { vi.mocked(invoke).mockReset(); });

describe("pulse store against the host commands", () => {
  it("does nothing before a repository is loaded", async () => {
    host();
    const store = createPulseStore();
    await store.reload();
    await store.setLimit(10);
    await store.recordSnapshot(100);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("loads with the default window, then reloads and re-windows the same repository", async () => {
    host();
    const store = createPulseStore();
    await store.load("/repo");
    await store.setLimit(250);
    await store.reload();
    await settle();
    expect(callsTo("cmd_get_pulse_report")).toEqual([
      { repoPath: "/repo", maxCommits: DEFAULT_PULSE_WINDOW },
      { repoPath: "/repo", maxCommits: 250 },
      { repoPath: "/repo", maxCommits: 250 },
    ]);
    expect(get(store).maxCommits).toBe(250);
  });

  it("records today's figures and reads the history back", async () => {
    host();
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-03-04T23:59:59.999Z"));
    const store = createPulseStore();
    await store.load("/repo");
    await settle();
    const before = callsTo("cmd_get_pulse_snapshots").length;
    await store.recordSnapshot(1234);
    await settle();
    expect(callsTo("cmd_record_pulse_snapshot")).toEqual([
      {
        repoPath: "/repo",
        snapshot: {
          day: "2026-03-04",
          total_commits: 7,
          total_loc: 1234,
          bus_factor: 2,
          coverage_pct: null,
          snapshot_json: JSON.stringify({ commits: 7, half_life_days: 30 }),
        },
      },
    ]);
    expect(callsTo("cmd_get_pulse_snapshots")).toHaveLength(before + 1);
    expect(get(store).snapshotsError).toBeNull();
  });

  it("says a snapshot that did not persist failed", async () => {
    host(true);
    const store = createPulseStore();
    await store.load("/repo");
    await settle();
    await store.recordSnapshot(1);
    expect(get(store).snapshotsError).toContain("disk full");
  });
});
