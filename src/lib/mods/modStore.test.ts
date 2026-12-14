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
  MAX_COMBINED_MOD_CSS_BYTES,
  activeModPaletteCommands,
  buildInjectedCss,
  createGeneration,
  failClosedSnapshot,
  featureChangeDetector,
  modStore,
} from "./modStore";
import type { InstalledModView, ModsSnapshot } from "./types";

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

function makeCssMod(id: string, sanitizedCss: string, active = true): InstalledModView {
  return {
    manifest: {
      schema: "waylode-mod/1",
      id,
      name: id,
      version: "1.0.0",
      description: "",
      author: "",
      tier: 1,
      requires_features: [],
      css_file: "theme.css",
      palette_commands: [],
      slots: [],
    },
    enabled: active,
    active,
    contentSha256: "a".repeat(64),
    needsConsent: false,
    consentReason: null,
    sanitizedCss,
    cssBytes: sanitizedCss.length,
    cssWarnings: [],
    blockedByFeatures: [],
    error: null,
    installDir: `/mods/${id}`,
  };
}

describe("combined mod CSS byte budget safety floor", () => {
  it("injects active mod CSS verbatim while within the 128 KiB combined cap", () => {
    const cssA = "[data-waylode-moddable=\"true\"] .a { color: rgb(var(--c-text)); }\n";
    const cssB = "[data-waylode-moddable=\"true\"] .b { background-color: rgb(var(--c-surface) / 0.8); }\n";
    const snap: ModsSnapshot = {
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [makeCssMod("mod-a", cssA), makeCssMod("mod-b", cssB), makeCssMod("mod-off", cssA, false)],
    };
    const res = buildInjectedCss(snap);
    expect(res.skippedModIds).toEqual([]);
    expect(res.totalBytes).toBe(cssA.length + cssB.length);
    expect(res.css).toBe(`/* mod:mod-a */\n${cssA}\n/* mod:mod-b */\n${cssB}`);
  });

  it("stops injecting once the combined 128 KiB byte cap is reached without truncating stylesheets", () => {
    const chunk = "a".repeat(50 * 1024);
    const snap: ModsSnapshot = {
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [makeCssMod("mod-a", chunk), makeCssMod("mod-b", chunk), makeCssMod("mod-c", chunk)],
    };
    const res = buildInjectedCss(snap);
    expect(MAX_COMBINED_MOD_CSS_BYTES).toBe(128 * 1024);
    expect(res.totalBytes).toBe(100 * 1024);
    expect(res.skippedModIds).toEqual(["mod-c"]);
    expect(res.css).toContain("/* mod:mod-a */");
    expect(res.css).toContain("/* mod:mod-b */");
    expect(res.css).not.toContain("/* mod:mod-c */");
  });

  it("returns empty CSS in safe mode", () => {
    const snap: ModsSnapshot = {
      safeMode: true,
      safeModeReason: "safe",
      modsDir: "/mods",
      mods: [makeCssMod("mod-a", ".a { padding: 4px; }")],
    };
    const res = buildInjectedCss(snap);
    expect(res.css).toBe("");
    expect(res.totalBytes).toBe(0);
    expect(res.skippedModIds).toEqual([]);
  });
});
