import { get, writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  list: [] as unknown[],
  fail: false,
  holds: [] as (Promise<void> | undefined)[],
  dirs: [] as string[],
}));
vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args: unknown) => {
    if (command !== "cmd_mods_list") throw new Error("unexpected " + command);
    const n = calls.list.length;
    calls.list.push(args);
    if (calls.holds[n]) await calls.holds[n];
    if (calls.fail) throw new Error("mods directory unreadable");
    return {
      safeMode: false,
      safeModeReason: null,
      modsDir: calls.dirs[n] ?? "/mods",
      mods: [
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "m",
            name: "M",
            version: "1",
            description: "",
            author: "",
            tier: 1,
            requires_features: [],
            palette_commands: [{ id: "go", label: "Go", action_id: "view.code" }],
            slots: [],
          },
          enabled: true,
          active: true,
          contentSha256: "x",
          needsConsent: false,
          consentReason: null,
          sanitizedCss: ".a { color: red }",
          cssWarnings: [],
          blockedByFeatures: [],
          error: null,
          installDir: "/mods/m",
        },
      ],
    };
  }),
}));

import {
  createGeneration,
  activeModPaletteCommands,
  failClosedSnapshot,
  featureChangeDetector,
  modStore,
  projectSlots,
} from "./modStore";
import type { ModsSnapshot } from "./types";

beforeEach(() => {
  calls.list = [];
  calls.fail = false;
  calls.holds = [];
  calls.dirs = [];
});

describe("the pure parts", () => {
  it("the first list is the baseline; only a different list is a change, in any order", () => {
    const changed = featureChangeDetector();
    expect(changed(["view:mavi"])).toBe(false);
    expect(changed(["view:mavi"])).toBe(false);
    expect(changed(["bg:ci-watch", "view:mavi"])).toBe(true);
    expect(changed(["view:mavi", "bg:ci-watch"])).toBe(false);
    expect(changed([])).toBe(true);
  });

  it("a failed read yields a snapshot with nothing active and the reason", () => {
    const snap = failClosedSnapshot(new Error("boom"));
    expect(snap.mods).toEqual([]);
    expect(snap.error).toBe("boom");
    expect(activeModPaletteCommands(snap)).toEqual([]);
    expect(failClosedSnapshot("plain").error).toBe("plain");
  });

  it("projects typed button action_id to camelCase actionId and includes sidebar:footer", () => {
    const snap: ModsSnapshot = {
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "sidebar-mod",
            name: "Sidebar Mod",
            version: "1.0.0",
            description: "",
            author: "",
            tier: 1,
            requires_features: [],
            palette_commands: [],
            slots: [
              {
                id: "sync-btn",
                slot: "sidebar:footer",
                priority: 10,
                requires_feature: null,
                node: {
                  kind: "button",
                  label: "Sync",
                  title: "Fetch remotes",
                  action_id: "repo.fetch",
                  tone: "accent",
                },
              },
              {
                id: "status-badge",
                slot: "statusbar:left",
                priority: null,
                requires_feature: "view:code",
                node: { kind: "badge", text: "Live", title: null, tone: "ok" },
              },
              {
                id: "unknown-slot",
                slot: "header:bogus",
                node: { kind: "divider" },
              },
            ],
          },
          enabled: true,
          active: true,
          contentSha256: "abc",
          needsConsent: false,
          consentReason: null,
          sanitizedCss: null,
          cssWarnings: [],
          blockedByFeatures: [],
          error: null,
          installDir: "/mods/sidebar-mod",
        },
      ],
    };

    const projected = projectSlots(snap);
    expect(projected).toEqual([
      {
        id: "sidebar-mod:sync-btn",
        modId: "sidebar-mod",
        slot: "sidebar:footer",
        priority: 10,
        requiresFeature: undefined,
        node: {
          kind: "button",
          label: "Sync",
          title: "Fetch remotes",
          actionId: "repo.fetch",
          tone: "accent",
        },
      },
      {
        id: "sidebar-mod:status-badge",
        modId: "sidebar-mod",
        slot: "statusbar:left",
        priority: undefined,
        requiresFeature: "view:code",
        node: {
          kind: "badge",
          text: "Live",
          title: undefined,
          tone: "ok",
        },
      },
    ]);

    expect(projectSlots({ ...snap, safeMode: true })).toEqual([]);
  });
});

describe("following Settings → Features", () => {
  it("re-reads the mods when the disabled list changes, not on the first value or a repeat", async () => {
    const source = writable({ disabled: [] as readonly string[] });
    const stop = modStore.followFeatures(source);
    expect(calls.list).toEqual([]);
    source.set({ disabled: [] });
    source.set({ disabled: ["view:code"] });
    await vi.waitFor(() => expect(calls.list.length).toBe(1));
    expect(calls.list[0]).toMatchObject({ disabledFeatures: expect.any(Array) });
    source.set({ disabled: ["view:code"] });
    expect(calls.list.length).toBe(1);
    stop();
    source.set({ disabled: [] });
    expect(calls.list.length).toBe(1);
  });

  it("a refresh that fails removes every mod command and keeps the error", async () => {
    await modStore.refresh();
    expect(activeModPaletteCommands(get(modStore)).length).toBe(1);
    calls.fail = true;
    await modStore.refresh();
    const snap = get(modStore);
    expect(snap.mods).toEqual([]);
    expect(snap.error).toBe("mods directory unreadable");
    expect(activeModPaletteCommands(snap)).toEqual([]);
  });
});

describe("an older answer never overwrites a newer one", () => {
  it("only the newest token is current", () => {
    const g = createGeneration();
    const a = g.next();
    const b = g.next();
    expect(g.isCurrent(a)).toBe(false);
    expect(g.isCurrent(b)).toBe(true);
  });

  it("a slow refresh that started first is dropped when a quicker one finished after it", async () => {
    let release: () => void = () => {};
    calls.holds[0] = new Promise<void>((resolve) => {
      release = resolve;
    });
    calls.dirs = ["/older", "/newer"];
    const slow = modStore.refresh(); // call 0, held
    const quick = modStore.refresh(); // call 1, answers at once
    const newer = await quick;
    expect(newer.modsDir).toBe("/newer");
    expect(get(modStore).modsDir).toBe("/newer");
    release();
    const late = await slow;
    // The late answer is not adopted: the store still holds the newer one.
    expect(late.modsDir).toBe("/newer");
    expect(get(modStore).modsDir).toBe("/newer");
  });

  it("a late failure cannot wipe a newer good answer either", async () => {
    let release: () => void = () => {};
    calls.holds[0] = new Promise<void>((resolve) => {
      release = resolve;
    });
    calls.fail = false;
    const slow = modStore.refresh();
    const quick = await modStore.refresh();
    expect(quick.mods.length).toBe(1);
    calls.fail = true;
    release();
    await slow;
    expect(get(modStore).mods.length).toBe(1);
    expect(get(modStore).error ?? null).toBeNull();
  });
});
