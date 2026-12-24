// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The listeners as the app installs them: Tauri's own `listen`, gated on running inside Tauri. */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { isTauri } from "../platform";
import { listen } from "@tauri-apps/api/event";
import { agentEvents, createAgentEventBus, installChildSpawnListener, pendingChildSpawns, resetPendingChildSpawnsForTests } from "./agentEvents";

vi.mock("../platform", () => ({ isTauri: vi.fn(() => true) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

const handlers = new Map<string, (event: { payload: unknown }) => void>();
const release = vi.fn();
const spawned = { id: "c1", parent_session_id: "p1", repo_path: "/repo" };

beforeEach(() => {
  handlers.clear();
  release.mockClear();
  resetPendingChildSpawnsForTests();
  vi.mocked(isTauri).mockReturnValue(true);
  vi.mocked(listen).mockReset();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event, handler as (e: { payload: unknown }) => void);
    return release;
  });
});

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("app-wide agent events", () => {
  it("attaches through Tauri, delivers a spawned child, and releases every listener on unsubscribe", async () => {
    const seen: string[] = [];
    const stop = agentEvents.subscribePanelEvents({ onChildSpawned: (p) => seen.push(p.id) });
    await settle();
    handlers.get("terminal-child-spawned")?.({ payload: spawned });
    handlers.get("terminal-child-spawned")?.({ payload: { id: 7 } });
    expect(seen).toEqual(["c1"]);
    stop();
    expect(release).toHaveBeenCalledTimes(vi.mocked(listen).mock.calls.length);
  });

  it("outside Tauri never calls listen", async () => {
    vi.mocked(isTauri).mockReturnValue(false);
    const stop = agentEvents.subscribePanelEvents({});
    const uninstall = await installChildSpawnListener();
    await settle();
    expect(listen).not.toHaveBeenCalled();
    stop();
    uninstall();
  });

  it("the boot listener queues spawns through Tauri", async () => {
    const uninstall = await installChildSpawnListener();
    handlers.get("terminal-child-spawned")?.({ payload: spawned });
    expect(get(pendingChildSpawns).map((p) => p.id)).toEqual(["c1"]);
    uninstall();
    expect(release).toHaveBeenCalledTimes(2);
  });

  it("keeps the other listeners when one event cannot be listened for", async () => {
    const released = vi.fn();
    const seen: string[] = [];
    const bus = createAgentEventBus(async (event, handler) => {
      if (event === "terminal-agent-meta") throw new Error("unavailable");
      handlers.set(event, handler as (e: { payload: unknown }) => void);
      return released;
    });
    const stop = bus.subscribePanelEvents({ onChildSpawned: (p) => seen.push(p.id) });
    await settle();
    handlers.get("terminal-child-spawned")?.({ payload: spawned });
    expect(seen).toEqual(["c1"]);
    stop();
    expect(released).toHaveBeenCalledTimes(4);
  });
});
