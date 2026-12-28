// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke, ipcErrorKind: () => null }));

import { featureStore } from "../features/featureStore";
import { interfaceStore } from "../stores/interfaceStore";
import { keymapStore } from "../stores/keymapStore";
import { canonical } from "./folderSync";
import { applySyncedSettings, folderSync, readSyncedSettings, startFolderSync } from "./folderSyncLive";
import { PROFILE_ALLOWLIST_KEYS } from "./profiles";

const features = (disabled: string[]) => ({ disabled, managed: [] as string[], unreadable: false, error: null, knownBackground: [] });

/** What Rust's two files hold. */
let shared: string | null;
let folder: string | null;
let base: string | null;
/** The page's own storage, which outlives a restart of the app. */
let stored: Map<string, string>;
const status = () => ({ folder, text: shared, revision: shared, base, computer: "me", problem: null });

function answer(command: string, args?: Record<string, unknown>): unknown {
  switch (command) {
    case "cmd_settings_folder_status":
      return status();
    case "cmd_settings_folder_commit":
      if (args!.revision !== shared) return { stale: true, status: status() };
      if (args!.text !== null) shared = args!.text as string;
      base = args!.base as string;
      return { stale: false, status: status() };
    case "cmd_features_save":
      return features(args!.disabled as string[]);
    default:
      throw new Error(`unexpected ${command}`);
  }
}

beforeEach(() => {
  [shared, folder, base] = [null, "/shared", null];
  stored = new Map();
  vi.stubGlobal("window", { localStorage: storage() });
  invoke.mockReset();
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => answer(command, args));
  interfaceStore.reset();
  featureStore.hydrate(features([]));
  keymapStore.resetToDefaults();
  keymapStore.applySnapshot({ ...keymapSnapshot() });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  keymapStore.setPersistenceHandler(null);
});

function storage() {
  return {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => void stored.set(key, value),
    removeItem: (key: string) => void stored.delete(key),
  };
}

/** The app as it starts again: every store reads what was saved. */
async function restarted() {
  vi.resetModules();
  const live = await import("./folderSyncLive");
  const prefs = (await import("../stores/interfaceStore")).interfaceStore;
  (await import("../features/featureStore")).featureStore.hydrate(features([]));
  (await import("../stores/keymapStore")).keymapStore.applySnapshot(keymapSnapshot());
  return { sync: live.folderSync, prefs };
}
const inFile = () => JSON.parse(shared!).settings as Record<string, unknown>;

function keymapSnapshot() {
  const { keys } = keymapStore.getState();
  return { config_dir: "/config", file_exists: true, ui: {}, keys, errors: [], revision: 1, migrated: false } as Parameters<typeof keymapStore.applySnapshot>[0];
}

describe("what is synced", () => {
  it("is the profile's allow-list without zen mode, and nothing else", () => {
    const allowed = new Set<string>([...PROFILE_ALLOWLIST_KEYS, "disabledFeatures", "keybindings"]);
    allowed.delete("zenMode");
    expect(new Set(Object.keys(readSyncedSettings()))).toEqual(allowed);
  });

  it("never holds a secret, a path, an approval or a protection, whatever the settings hold", async () => {
    // Someone's whole store, with every other setting made recognisable.
    const all = get(interfaceStore) as unknown as Record<string, unknown>;
    const others = Object.keys(all).filter((key) => !(PROFILE_ALLOWLIST_KEYS as readonly string[]).includes(key));
    expect(others.length).toBeGreaterThan(5);
    await folderSync.sync();
    const written = Object.keys(JSON.parse(shared!).settings);
    for (const key of [...others, "zenMode"]) expect(written, key).not.toContain(key);
    expect(shared).not.toMatch(/token|secret|password|trust|consent|claude_allowed|protection|recipe|\/config|\/shared/i);
  });

  it("cannot be used to set anything outside the allow-list", async () => {
    const before = canonical(get(interfaceStore));
    const { refused: skipped } = await applySyncedSettings({
      checkForUpdates: true, autoScanGithubAlerts: true, zenMode: true, claude_allowed: true, density: "enormous", fontUi: "x;}body{",
    });
    expect(canonical(get(interfaceStore))).toBe(before);
    expect(skipped).toEqual(expect.arrayContaining(["checkForUpdates", "claude_allowed", "density", "fontUi"]));
    expect(invoke).not.toHaveBeenCalled();
  });

  it("leaves out features and shortcuts that have not been read, so a guess is not sent", () => {
    featureStore.hydrate({ ...features([]), unreadable: true });
    keymapStore.applySnapshot({ ...keymapSnapshot(), errors: [{ file: "keybindings.json", message: "bad", sidecar_path: "" }] });
    const settings = readSyncedSettings();
    expect(settings).not.toHaveProperty("disabledFeatures");
    expect(settings).not.toHaveProperty("keybindings");
    expect(settings).toHaveProperty("density");
  });
});

describe("applying", () => {
  it("gives back what was read, so two computers do not write in turns", async () => {
    keymapStore.setLeaderKey("");
    interfaceStore.applySettingsPatch({ density: "spacious", hiddenViews: [], customAccent: "#abcdef" });
    await featureStore.setFeature("bg:ci-watch", false);
    const there = readSyncedSettings();
    interfaceStore.reset();
    featureStore.hydrate(features([]));
    keymapStore.resetToDefaults();
    expect(canonical(readSyncedSettings())).not.toBe(canonical(there));
    expect(await applySyncedSettings(there)).toEqual({ values: there, refused: [], problem: null });
    expect(canonical(readSyncedSettings())).toBe(canonical(there));
  });

  it("says why when features cannot be saved, and still sets the rest", async () => {
    invoke.mockRejectedValue(new Error("tools.json is locked"));
    const { values, problem } = await applySyncedSettings({ disabledFeatures: ["bg:ci-watch"], density: "spacious" });
    expect(problem).toBe("tools.json is locked");
    expect(values).toEqual({ density: "spacious" });
    expect(get(interfaceStore).density).toBe("spacious");
  });

  it.each([
    ["is full", { localStorage: { getItem: () => null, setItem: () => { throw new Error("full"); } } }],
    ["is blocked", { get localStorage(): Storage { throw new Error("SecurityError"); } }],
  ])("does not take what could not be saved, and puts it back, when storage %s", async (_why, blocked) => {
    const before = readSyncedSettings();
    const shortcuts = { ...(before.keybindings as object), leaderKey: "Alt+Space" };
    keymapStore.setPersistenceHandler(async () => false);
    vi.stubGlobal("window", blocked);
    try {
      const { values, problem } = await applySyncedSettings({ keybindings: shortcuts, density: "spacious" });
      expect(values).toEqual({});
      expect(problem).toMatch(/Couldn't save/);
      expect(canonical(readSyncedSettings())).toBe(canonical(before));
    } finally {
      vi.unstubAllGlobals();
      keymapStore.setPersistenceHandler(null);
    }
  });

  it("does not make a policy's choice the person's when the policy goes first", async () => {
    const all = ["bg:ci-watch", "surface:fleet"];
    featureStore.hydrate({ ...features(all), managed: ["surface:fleet"] });
    // The answer to a save that is still running when this one is asked.
    invoke.mockImplementationOnce(async () => features(["bg:ci-watch"]));
    const earlier = featureStore.setFeature("bg:ci-watch", false);
    const applied = applySyncedSettings({ disabledFeatures: ["view:mavi"] });
    await earlier;
    expect((await applied).values).toEqual({ disabledFeatures: ["view:mavi"] });
    expect(invoke.mock.calls.at(-1)![1]).toEqual({ disabled: ["view:mavi"], base: ["bg:ci-watch"] });
  });

  it("neither passes on what an organization policy turned off, nor tries to turn it on", async () => {
    featureStore.hydrate({ ...features(["bg:ci-watch", "surface:fleet"]), managed: ["surface:fleet"] });
    expect(readSyncedSettings().disabledFeatures).toEqual(["bg:ci-watch"]);
    invoke.mockImplementation(async (_command: string, args: Record<string, unknown>) => ({
      ...features(args.disabled as string[]), managed: ["surface:fleet"],
    }));
    const { values, problem, refused } = await applySyncedSettings({ disabledFeatures: [] });
    expect(invoke.mock.calls[0]![1]).toEqual({ disabled: ["surface:fleet"], base: ["bg:ci-watch", "surface:fleet"] });
    expect([values, problem, refused]).toEqual([{ disabledFeatures: [] }, null, []]);
  });
});

describe("what is saved here", () => {
  it.each([
    ["cleared", (key: string) => void stored.delete(key)],
    ["damaged", (key: string) => void stored.set(key, "{")],
  ])("is asked about, not replaced by defaults in the folder, when storage was %s", async (_how, lose) => {
    interfaceStore.applySettingsPatch({ density: "spacious", tabWidth: 8 });
    await folderSync.sync();
    const key = [...stored.keys()].find((name) => stored.get(name)!.includes('"settingsFolderComputer":"me"'))!;
    // An ordinary restart is in step, and an edit made there goes out.
    const usual = await restarted();
    usual.prefs.applySettingsPatch({ tabWidth: 4 });
    await usual.sync.sync();
    expect([get(usual.sync).conflicts, inFile().density, inFile().tabWidth]).toEqual([[], "spacious", 4]);

    lose(key);
    const after = shared;
    for (let start = 0; start < 2; start += 1) {
      const { sync, prefs } = await restarted();
      await sync.sync();
      expect(get(sync).conflicts.map((conflict) => conflict.key)).toContain("density");
      expect(shared).toBe(after);
      // Saved, so the next start finds preferences, but not ones that were synced.
      prefs.applySettingsPatch({ showGraphAvatars: !get(prefs).showGraphAvatars });
      prefs.flush();
    }
  });

  it("goes out when the person restores the defaults, which is a choice and not a loss", async () => {
    interfaceStore.applySettingsPatch({ density: "spacious" });
    await folderSync.sync();
    interfaceStore.restoreUserDefaults();
    await folderSync.sync();
    expect([get(folderSync).conflicts, inFile().density]).toEqual([[], get(interfaceStore).density]);
    expect(inFile().density).not.toBe("spacious");
  });

  it("is saved before a value from the folder counts as agreed", async () => {
    await folderSync.sync();
    const doc = JSON.parse(shared!);
    doc.settings.density = "spacious";
    shared = JSON.stringify(doc);
    let atCommit: string | null = null;
    invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "cmd_settings_folder_commit") atCommit = [...stored.values()].join();
      return answer(command, args);
    });
    await folderSync.sync();
    expect(atCommit).toContain('"density":"spacious"');
  });

  it.each([
    ["is full", { localStorage: { getItem: () => null, setItem: () => { throw new Error("full"); } } }],
    ["is blocked", { get localStorage(): Storage { throw new Error("SecurityError"); } }],
    ["is missing", {}],
  ])("is neither sent out nor agreed when it cannot be saved, when storage %s", async (_why, unusable) => {
    await folderSync.sync();
    const [text, agreed] = [shared, base];
    vi.stubGlobal("window", unusable);
    interfaceStore.applySettingsPatch({ density: "spacious" });
    await folderSync.sync();
    expect([shared, base]).toEqual([text, agreed]);
    expect(get(folderSync).problem).toMatch(/could not save its settings/);
  });

  it("publishes nothing from a start with storage blocked", async () => {
    interfaceStore.applySettingsPatch({ density: "spacious" });
    await folderSync.sync();
    const [text, agreed] = [shared, base];
    vi.stubGlobal("window", { get localStorage(): Storage { throw new Error("SecurityError"); } });
    const { sync } = await restarted();
    await sync.sync();
    expect([shared, base]).toEqual([text, agreed]);
    expect(get(sync).problem).toMatch(/could not save its settings/);
  });

  it("waits for the shortcuts file, and does not count shortcuts it refused", async () => {
    const theirs = readSyncedSettings().keybindings as { keys: { global: Record<string, string> } };
    const incoming = { keybindings: { ...theirs, keys: { ...theirs.keys, global: { ...theirs.keys.global, "Alt+Shift+F": "git.fetch" } } } };
    let finish: (written: boolean) => void = () => {};
    keymapStore.setPersistenceHandler(() => new Promise<boolean>((resolve) => { finish = resolve; }));
    let done = false;
    const applying = applySyncedSettings(incoming).then((applied) => { done = true; return applied; });
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(done).toBe(false);
    finish(false);
    expect(await applying).toMatchObject({ values: {}, problem: "Couldn't save the keyboard shortcuts." });
    await folderSync.sync();
    expect(inFile()).not.toHaveProperty("keybindings");
  });

  it("does not ask again about shortcuts after they are read back from their file", async () => {
    await folderSync.sync();
    const doc = JSON.parse(shared!);
    // One computer's file without rows that loading adds back here.
    const { global } = doc.settings.keybindings.keys;
    for (const chord of Object.keys(global)) if (global[chord].startsWith("repo.")) delete global[chord];
    global["Alt+Shift+F"] = "git.fetch";
    shared = JSON.stringify(doc);
    await folderSync.sync();
    await folderSync.resolve(get(folderSync).conflicts, "file");
    expect(get(folderSync).conflicts).toEqual([]);
    const text = shared;
    const { keys, preset, leaderKey } = keymapStore.getState();
    keymapStore.applySnapshot({ ...keymapSnapshot(), keys: { ...keys, preset, leader_key: leaderKey } });
    await folderSync.sync();
    // Nor is what loading added sent out as a change made here.
    expect([get(folderSync).conflicts, shared]).toEqual([[], text]);
  });
});

describe("while the app runs", () => {
  const window = () => {
    const target = new EventTarget();
    return target as unknown as Window;
  };
  const calls = (name: string) => invoke.mock.calls.filter(([command]) => command === name).length;

  it("syncs at start and on focus, and writes a burst of changes once", async () => {
    vi.useFakeTimers();
    const target = window();
    const stop = startFolderSync(target);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(JSON.parse(shared!).settings.density).toBe(get(interfaceStore).density);
    const commits = calls("cmd_settings_folder_commit");
    for (const uiFontScale of [1.1, 1.2, 1.3]) interfaceStore.applySettingsPatch({ uiFontScale });
    interfaceStore.applySettingsPatch({ zenMode: true });
    await vi.advanceTimersByTimeAsync(5_000);
    expect(calls("cmd_settings_folder_commit")).toBe(commits + 1);
    expect(JSON.parse(shared!).settings.uiFontScale).toBe(1.3);

    const doc = JSON.parse(shared!);
    doc.settings.density = "spacious";
    doc.history.density.other = 1;
    shared = JSON.stringify(doc);
    target.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(5_000);
    expect(get(interfaceStore).density).toBe("spacious");
    expect(calls("cmd_settings_folder_commit")).toBe(commits + 2);
    stop();
    interfaceStore.applySettingsPatch({ uiFontScale: 1 });
    target.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(5_000);
    expect(calls("cmd_settings_folder_commit")).toBe(commits + 2);
  });

  it("with no folder, asks once and then stays quiet", async () => {
    vi.useFakeTimers();
    folder = null;
    const target = window();
    const stop = startFolderSync(target);
    await vi.advanceTimersByTimeAsync(1_000);
    interfaceStore.applySettingsPatch({ uiFontScale: 1.2 });
    target.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(5_000);
    expect(invoke.mock.calls.map(([command]) => command)).toEqual(["cmd_settings_folder_status"]);
    stop();
  });
});
