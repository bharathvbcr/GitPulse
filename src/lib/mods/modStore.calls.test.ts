// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The commands each mod action sends, and what an answer puts on screen. */

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const state = vi.hoisted(() => ({
  calls: [] as [string, unknown][],
  answer: undefined as unknown,
  hold: null as Promise<void> | null,
}));
vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args?: unknown) => {
    state.calls.push([command, args]);
    const answer = state.answer;
    const hold = state.hold;
    state.hold = null;
    if (hold) await hold;
    return answer;
  }),
}));
vi.mock("../features/featureStore", async () => {
  const { writable } = await import("svelte/store");
  return { featureStore: writable({ disabled: ["view:mavi"] }) };
});

import { exportToolsConfig, importToolsConfig, modStore } from "./modStore";
import { slotRegistry } from "../ui/slotRegistry";

const snapshot = (dir: string, slots: unknown[] = []) => ({
  safeMode: false,
  safeModeReason: null,
  modsDir: dir,
  mods: [{ manifest: { id: "m", slots, palette_commands: [] }, active: true, sanitizedCss: "" }],
});
const disabledFeatures = ["view:mavi"];

beforeEach(() => {
  state.calls = [];
  state.answer = snapshot("/mods");
  state.hold = null;
});

describe("mod actions", () => {
  it.each([
    ["install", () => modStore.install("src"), "cmd_mods_install", { source: "src" }],
    ["enable with a hash", () => modStore.setEnabled("m", true, "abc"), "cmd_mods_set_enabled", { modId: "m", enabled: true, expectedSha256: "abc" }],
    ["disable without one", () => modStore.setEnabled("m", false), "cmd_mods_set_enabled", { modId: "m", enabled: false, expectedSha256: null }],
    ["uninstall", () => modStore.uninstall("m"), "cmd_mods_uninstall", { modId: "m" }],
    ["approve consent", () => modStore.approveConsent("m", "abc"), "cmd_mods_approve_consent", { modId: "m", sha256: "abc" }],
    ["safe mode with a reason", () => modStore.setSafeMode(true, "why"), "cmd_mods_safe_mode", { enabled: true, reason: "why" }],
    ["safe mode off", () => modStore.setSafeMode(false), "cmd_mods_safe_mode", { enabled: false, reason: null }],
  ] as const)("%s sends its command and adopts the answer", async (_name, run, command, args) => {
    state.answer = snapshot("/after");
    const result = await run();
    expect(state.calls).toEqual([[command, { ...args, disabledFeatures }]]);
    expect(result.modsDir).toBe("/after");
    expect(get(modStore).modsDir).toBe("/after");
  });

  it("an action answered after a newer one is dropped", async () => {
    let release: () => void = () => {};
    state.hold = new Promise<void>((resolve) => (release = resolve));
    state.answer = snapshot("/older");
    const slow = modStore.install("src");
    state.answer = snapshot("/newer");
    await modStore.uninstall("m");
    release();
    expect((await slow).modsDir).toBe("/newer");
    expect(get(modStore).modsDir).toBe("/newer");
  });

  it("publishes an active mod's known slots and nothing else", async () => {
    const node = { kind: "text", text: "hi" };
    state.answer = snapshot("/mods", [
      { id: "ok", slot: "sidebar:footer", priority: null, requires_feature: "view:code", node },
      { id: "bad", slot: "nowhere", priority: null, requires_feature: null, node },
    ]);
    await modStore.refresh();
    expect(get(slotRegistry)).toEqual([
      { id: "m:ok", modId: "m", slot: "sidebar:footer", priority: undefined, requiresFeature: "view:code", node },
    ]);
  });
});

describe("tools configuration", () => {
  it("exports what the backend returns and imports the payload unchanged", async () => {
    state.answer = { schema: "waylode.config.v1" };
    await expect(exportToolsConfig()).resolves.toEqual({ schema: "waylode.config.v1" });
    const payload = { a: 1 };
    await importToolsConfig(payload);
    expect(state.calls).toEqual([
      ["cmd_config_export", undefined],
      ["cmd_config_import", { payload }],
    ]);
  });
});

describe("slot nodes", () => {
  it("drops a node the bar cannot draw and keeps the ones beside it", async () => {
    const bad = [null, "text", {}, { kind: "video" }, { kind: "text" }, { kind: "button", label: "Go" }, { kind: "progress", label: "x" }];
    const good = [
      { kind: "badge", text: "3" },
      { kind: "button", label: "Go", actionId: "view.code" },
      { kind: "progress", label: "x", value: 1 },
      { kind: "spacer" },
    ];
    state.answer = snapshot("/mods", [...bad, ...good].map((node, i) => ({ id: `s${i}`, slot: "statusbar:left", node })));
    await modStore.refresh();
    expect(get(slotRegistry).map((entry) => entry.node)).toEqual(good);
  });
});

describe("slot order", () => {
  it("lists contributions by priority, not by the order a mod declared them", async () => {
    const node = { kind: "divider" };
    state.answer = snapshot("/mods", [
      { id: "later", slot: "sidebar:footer", priority: 50, node },
      { id: "first", slot: "sidebar:footer", priority: 1, node },
    ]);
    await modStore.refresh();
    expect(get(slotRegistry).map((entry) => entry.id)).toEqual(["m:first", "m:later"]);
  });
});
