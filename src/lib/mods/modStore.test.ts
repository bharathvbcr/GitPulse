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
import { parseSlotContributionNode } from "../ui/slotRegistry";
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

describe("projectSlots and slot node validation", () => {
  function snapshotWithSlots(slots: unknown[]): ModsSnapshot {
    return {
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "demo",
            name: "Demo",
            version: "1.0.0",
            description: "",
            author: "",
            tier: 1,
            requires_features: [],
            palette_commands: [],
            slots: slots as ModsSnapshot["mods"][number]["manifest"]["slots"],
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
          installDir: "/mods/demo",
        },
      ],
    };
  }

  it("projects valid sidebar:footer nodes and normalizes snake_case action_id and camelCase actionId", () => {
    const projected = projectSlots(
      snapshotWithSlots([
        {
          id: "footer-btn",
          slot: "sidebar:footer",
          priority: 10,
          node: { kind: "button", label: "Sync", action_id: "repo.sync", tone: "accent" },
        },
        {
          id: "legacy-btn",
          slot: "statusbar:right",
          node: { kind: "button", label: "Refresh", actionId: "repo.refresh" },
        },
        {
          id: "prog",
          slot: "sidebar:footer",
          node: { kind: "progress", label: "Index", value: 25, max: 50 },
        },
        {
          id: "sep",
          slot: "sidebar:footer",
          node: { kind: "divider" },
        },
      ]),
    );

    expect(projected).toEqual([
      {
        id: "demo:footer-btn",
        modId: "demo",
        slot: "sidebar:footer",
        priority: 10,
        requiresFeature: undefined,
        node: { kind: "button", label: "Sync", actionId: "repo.sync", tone: "accent" },
      },
      {
        id: "demo:legacy-btn",
        modId: "demo",
        slot: "statusbar:right",
        priority: undefined,
        requiresFeature: undefined,
        node: { kind: "button", label: "Refresh", actionId: "repo.refresh" },
      },
      {
        id: "demo:prog",
        modId: "demo",
        slot: "sidebar:footer",
        priority: undefined,
        requiresFeature: undefined,
        node: { kind: "progress", label: "Index", value: 25, max: 50 },
      },
      {
        id: "demo:sep",
        modId: "demo",
        slot: "sidebar:footer",
        priority: undefined,
        requiresFeature: undefined,
        node: { kind: "divider" },
      },
    ]);
  });

  it("drops malformed slot nodes and invalid progress bounds without throwing", () => {
    const projected = projectSlots(
      snapshotWithSlots([
        { id: "bad-kind", slot: "sidebar:footer", node: { kind: "html", html: "<b>x</b>" } },
        { id: "empty-text", slot: "sidebar:footer", node: { kind: "text", text: "   " } },
        { id: "bad-tone", slot: "sidebar:footer", node: { kind: "badge", text: "ok", tone: "neon" } },
        { id: "no-action", slot: "sidebar:footer", node: { kind: "button", label: "Run" } },
        { id: "nan-prog", slot: "sidebar:footer", node: { kind: "progress", label: "P", value: Number.NaN } },
        { id: "inf-prog", slot: "sidebar:footer", node: { kind: "progress", label: "P", value: 10, max: Number.POSITIVE_INFINITY } },
        { id: "zero-max", slot: "sidebar:footer", node: { kind: "progress", label: "P", value: 10, max: 0 } },
        { id: "neg-val", slot: "sidebar:footer", node: { kind: "progress", label: "P", value: -1, max: 100 } },
        { id: "   ", slot: "sidebar:footer", node: { kind: "spacer" } },
        { id: "unknown-slot", slot: "sidebar:header", node: { kind: "spacer" } },
        { id: "ok-spacer", slot: "sidebar:footer", node: { kind: "spacer" } },
        { id: "ok-spacer", slot: "sidebar:footer", node: { kind: "divider" } },
      ]),
    );

    expect(projected).toHaveLength(1);
    expect(projected[0].id).toBe("demo:ok-spacer");
    expect(projected[0].node).toEqual({ kind: "spacer" });
    expect(parseSlotContributionNode(null)).toBeNull();
    expect(parseSlotContributionNode([])).toBeNull();
  });
});
