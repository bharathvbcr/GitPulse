// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createRepoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { buildMenuState, type MenuState } from "./menuState";
import { createMenuSync, dropRefusedActions, MAX_REFUSED_ACTIONS } from "./menuSync";
import { UNKNOWN_ACTION_ERROR } from "./menuContract";
import { IpcError } from "../ipc/invoke";

/** The payload `cmd_set_menu_state` rejects with, as `IpcError` serialises it (wire_cases.json). */
const refusal = (id: string) => ({
  kind: "menu_action_refused",
  message: `${UNKNOWN_ACTION_ERROR}: ${id}`,
  detail: { id },
});

const state = () => buildMenuState(get(createRepoStore({ storage: null })), get(interfaceStore), "system", {}, false);
afterEach(() => vi.useRealTimers());
describe("serialized native menu updates", () => {
  it("coalesces scalar presentation values without dropping zero", async () => {
    let release: () => void = () => {};
    const send = vi.fn<(value: number) => Promise<void>>()
      .mockImplementationOnce(() => new Promise<void>((resolve) => { release = resolve; }))
      .mockResolvedValue(undefined);
    const sync = createMenuSync(send, vi.fn());
    sync.update(400);
    sync.update(560);
    sync.update(0);
    release();
    await vi.waitFor(() => expect(send.mock.calls).toEqual([[400], [0]]));
    sync.dispose();
  });
  it("coalesces a burst to its latest state and does not apply unchanged snapshots", async () => {
    let release: () => void = () => {};
    const send = vi.fn().mockImplementationOnce(() => new Promise<void>((resolve) => { release = resolve; })).mockResolvedValue(undefined);
    const sync = createMenuSync(send, vi.fn());
    const first = state();
    sync.update(first);
    sync.update({ ...first, trayDetail: "old" });
    sync.update({ ...first, trayDetail: "latest" });
    expect(send).toHaveBeenCalledTimes(1);
    release();
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(2));
    expect(send.mock.calls[1][0].trayDetail).toBe("latest");
    sync.update({ ...first, trayDetail: "latest" });
    expect(send).toHaveBeenCalledTimes(2);
    sync.dispose();
  });
  it("reports and retries failures with a bound, then allows a later update to recover", async () => {
    vi.useFakeTimers();
    const send = vi.fn().mockRejectedValue(new Error("bridge unavailable"));
    const failed = vi.fn();
    const sync = createMenuSync(send, failed);
    sync.update(state());
    await vi.runAllTimersAsync();
    expect(send).toHaveBeenCalledTimes(3);
    expect(failed).toHaveBeenCalledTimes(3);
    send.mockResolvedValue(undefined);
    sync.update(state());
    await vi.runAllTimersAsync();
    expect(send).toHaveBeenCalledTimes(4);
    sync.dispose();
  });
  it("cancels queued work and retries on disposal", async () => {
    vi.useFakeTimers();
    const send = vi.fn().mockRejectedValue(new Error("offline"));
    const sync = createMenuSync(send, vi.fn());
    sync.update(state());
    await Promise.resolve();
    sync.dispose();
    await vi.runAllTimersAsync();
    expect(send).toHaveBeenCalledTimes(1);
  });
  it("delivers a newer snapshot queued while the last retry fails", async () => {
    vi.useFakeTimers();
    let rejectLast: (error: Error) => void = () => {};
    const send = vi.fn().mockRejectedValueOnce(new Error("offline"))
      .mockRejectedValueOnce(new Error("offline"))
      .mockImplementationOnce(() => new Promise<void>((_, reject) => { rejectLast = reject; }))
      .mockResolvedValue(undefined);
    const sync = createMenuSync(send, vi.fn());
    sync.update(state());
    await vi.advanceTimersByTimeAsync(1500);
    expect(send).toHaveBeenCalledTimes(3);
    const latest = { ...state(), trayDetail: "Latest status" };
    sync.update(latest);
    rejectLast(new Error("last attempt failed"));
    await vi.runAllTimersAsync();
    expect(send).toHaveBeenCalledTimes(4);
    expect(send).toHaveBeenLastCalledWith(latest);
    sync.dispose();
  });
});

/** A native side that refuses, as `MenuState::validate` does, the first id it does not know. */
function nativeLacking(unknown: ReadonlySet<string>) {
  const applied: MenuState[] = [];
  const send = vi.fn(async (sent: MenuState) => {
    const id = [...sent.enabled, ...sent.checked, ...sent.labels.map((l) => l.id), sent.traySummary.id, ...Object.keys(sent.accelerators ?? {})]
      .find((candidate) => unknown.has(candidate));
    if (id !== undefined) throw refusal(id);
    applied.push(sent);
  });
  return { send, applied };
}

describe("a native refusal of one id costs that entry, not the menu", () => {
  it("strips the refused id, resends, and keeps it stripped without asking again", async () => {
    // The fault: the registry gained a section Rust's table did not.
    const drifted = "section:insights:drifted";
    const native = nativeLacking(new Set([drifted]));
    const refused = vi.fn();
    const send = dropRefusedActions(native.send, refused);
    const base = state();
    const withDrift: MenuState = {
      ...base,
      enabled: [...base.enabled, drifted],
      checked: [drifted],
      labels: [{ id: drifted, text: "Drifted" }],
      accelerators: { [drifted]: "Cmd+9" },
    };
    await send(withDrift);
    expect(refused).toHaveBeenCalledTimes(1);
    expect(refused.mock.calls[0][0]).toBe(drifted);
    expect(native.applied).toHaveLength(1);
    const applied = native.applied[0];
    expect(applied.enabled).toEqual(base.enabled);
    expect(applied.checked).toEqual([]);
    expect(applied.labels).toEqual([]);
    expect(applied.accelerators).toEqual({});
    await send({ ...withDrift, trayDetail: "later" });
    expect(native.send).toHaveBeenCalledTimes(3);
    expect(refused).toHaveBeenCalledTimes(1);
    expect(native.applied[1].enabled).not.toContain(drifted);
  });

  it.each([
    ["a label", { labels: [{ id: "drifted", text: "Drifted" }, { id: "fetch", text: "Fetch" }] }, { labels: [{ id: "fetch", text: "Fetch" }] }],
    ["a shortcut", { accelerators: { drifted: "Cmd+9", fetch: "Cmd+F" } }, { accelerators: { fetch: "Cmd+F" } }],
  ])("strips an id that only %s names", async (_name, extra, kept) => {
    const native = nativeLacking(new Set(["drifted"]));
    const refused = vi.fn();
    await dropRefusedActions(native.send, refused)({ ...state(), ...extra });
    expect(refused.mock.calls.map(([id]) => id)).toEqual(["drifted"]);
    expect(native.applied[0]).toMatchObject(kept);
  });

  it("does not add a shortcuts list to a payload that had none", async () => {
    const native = nativeLacking(new Set(["drifted"]));
    const { accelerators: _none, ...base } = state();
    await dropRefusedActions(native.send, vi.fn())({ ...base, enabled: ["open", "drifted"] });
    expect(native.applied[0]).not.toHaveProperty("accelerators");
  });

  it("falls a refused tray summary back to open", async () => {
    const native = nativeLacking(new Set(["section:history:graph"]));
    const send = dropRefusedActions(native.send, vi.fn());
    await send({ ...state(), traySummary: { id: "section:history:graph", text: "Graph" } });
    expect(native.applied[0].traySummary).toEqual({ id: "open", text: "Graph" });
  });

  it("reads the id from an IpcError the invoke wrapper already typed", async () => {
    const send = vi.fn()
      .mockRejectedValueOnce(new IpcError("menu_action_refused", "refused", { id: "fleet-x" }))
      .mockResolvedValue(undefined);
    const refused = vi.fn();
    await dropRefusedActions(send, refused)({ ...state(), enabled: ["open", "fleet-x"] });
    expect(refused.mock.calls[0][0]).toBe("fleet-x");
    expect(send.mock.calls[1][0].enabled).toEqual(["open"]);
  });

  it.each([
    ["an unclassified refusal", { kind: "unclassified", message: "Native menu state contains an invalid label" }],
    // Never read from the message: a string that looks like a refusal is not one.
    ["a bare string naming an id", `${UNKNOWN_ACTION_ERROR}: open`],
    // Rust omits the detail for an id too long to echo verbatim.
    ["a refusal without an id", { kind: "menu_action_refused", message: "x" }],
  ])("rethrows %s without retrying it", async (_name, rejection) => {
    const send = vi.fn().mockRejectedValue(rejection);
    const refused = vi.fn();
    await expect(dropRefusedActions(send, refused)(state())).rejects.toBe(rejection);
    expect(send).toHaveBeenCalledTimes(1);
    expect(refused).not.toHaveBeenCalled();
  });

  it("rethrows when stripping did not help, rather than looping", async () => {
    // A refusal naming an id the payload does not carry: stripping changes nothing.
    const send = vi.fn().mockRejectedValue(refusal("not-in-the-payload"));
    const refused = vi.fn();
    await expect(dropRefusedActions(send, refused)(state())).rejects.toMatchObject({ detail: { id: "not-in-the-payload" } });
    expect(send).toHaveBeenCalledTimes(2);
    expect(refused).toHaveBeenCalledTimes(1);
  });

  it("gives up after a bounded number of distinct refusals", async () => {
    let n = 0;
    const send = vi.fn(async () => {
      throw refusal(`id-${n++}`);
    });
    const refused = vi.fn();
    await expect(dropRefusedActions(send, refused)(state())).rejects.toMatchObject({ kind: "menu_action_refused" });
    expect(refused).toHaveBeenCalledTimes(MAX_REFUSED_ACTIONS);
    expect(send).toHaveBeenCalledTimes(MAX_REFUSED_ACTIONS + 1);
  });

  it("recovers the menu through createMenuSync without a failure report", async () => {
    const native = nativeLacking(new Set(["section:insights:drifted"]));
    const failed = vi.fn();
    const sync = createMenuSync(dropRefusedActions(native.send, vi.fn()), failed);
    const base = state();
    sync.update({ ...base, enabled: [...base.enabled, "section:insights:drifted"] });
    await vi.waitFor(() => expect(native.applied).toHaveLength(1));
    expect(failed).not.toHaveBeenCalled();
    sync.dispose();
  });
});
