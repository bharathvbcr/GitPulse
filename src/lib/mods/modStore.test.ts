import { get, writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  list: [] as unknown[],
  fail: false,
  holds: [] as (Promise<void> | undefined)[],
  dirs: [] as string[],
  customSnapshot: null as unknown,
}));
vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args: unknown) => {
    if (command === "cmd_mods_safe_mode" || command === "cmd_mods_set_enabled") {
      if (calls.customSnapshot) return calls.customSnapshot;
    }
    if (command !== "cmd_mods_list") throw new Error("unexpected " + command);
    const n = calls.list.length;
    calls.list.push(args);
    if (calls.holds[n]) await calls.holds[n];
    if (calls.fail) throw new Error("mods directory unreadable");
    if (calls.customSnapshot) return calls.customSnapshot;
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
  activeModPaletteCommands,
  activeModThemes,
  createGeneration,
  extractActiveModThemes,
  failClosedSnapshot,
  featureChangeDetector,
  modStore,
} from "./modStore";
import { APPEARANCE_DEFAULTS, installAppearance, type AppearanceTarget } from "../ui/appearance/apply";
import type { ModsSnapshot } from "./types";

beforeEach(() => {
  calls.list = [];
  calls.fail = false;
  calls.holds = [];
  calls.dirs = [];
  calls.customSnapshot = null;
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

describe("activeModThemes validation, ordering, and safe mode", () => {
  const validDark = {
    schema: "waylode-theme/1",
    name: "Midnight Mod",
    appearance: "dark",
    colors: { base: "#0d1117", accent: "#58a6ff" },
  };
  const validDarkHigher = {
    schema: "waylode-theme/1",
    name: "Aurora Mod",
    appearance: "dark",
    colors: { base: "#121826", accent: "#a78bfa" },
  };
  const invalidTheme = {
    schema: "waylode-theme/1",
    name: "Bad",
    appearance: "dark",
    colors: { base: "not-a-hex", accent: "#58a6ff" },
    zIndex: 9999,
  };

  function makeMod(id: string, tier: number, active: boolean, themes: unknown[], css = ".gp-card { color: rgb(var(--c-accent)); }") {
    return {
      manifest: {
        schema: "waylode-mod/1" as const,
        id,
        name: id,
        version: "1.0.0",
        description: "",
        author: "",
        tier,
        requires_features: [],
        themes: ["themes/dark.json"],
        palette_commands: [],
        slots: [],
      },
      enabled: active,
      active,
      contentSha256: "a".repeat(64),
      needsConsent: false,
      consentReason: null,
      sanitizedCss: css,
      cssWarnings: [],
      themes,
      blockedByFeatures: [],
      error: null,
      installDir: `/mods/${id}`,
    };
  }

  it("validates bundled themes with themeSchema, drops invalid payloads, and orders by mod tier", () => {
    const snap: ModsSnapshot = {
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [
        makeMod("high-tier", 2, true, [validDarkHigher]),
        makeMod("inactive", 1, false, [validDark]),
        makeMod("low-tier", 1, true, [validDark, invalidTheme]),
      ],
    };
    const themes = extractActiveModThemes(snap);
    expect(themes.map((t) => t.name)).toEqual(["Midnight Mod", "Aurora Mod"]);
    expect(extractActiveModThemes({ ...snap, safeMode: true })).toEqual([]);
  });

  it("removes both #waylode-mod-styles and active mod theme tokens when disabling a mod or enabling safe mode", async () => {
    // Minimal fake document to exercise applyInjectedCss alongside installAppearance.
    const styles = new Map<string, { id: string; textContent: string | null; remove: () => void }>();
    const prevDocument = globalThis.document;
    globalThis.document = {
      getElementById: (id: string) => styles.get(id) ?? null,
      createElement: () => {
        const el = {
          id: "",
          textContent: null as string | null,
          remove() {
            styles.delete(el.id);
          },
        };
        return el;
      },
      head: {
        appendChild: (el: { id: string; textContent: string | null; remove: () => void }) => {
          styles.set(el.id, el);
          return el;
        },
      },
    } as unknown as Document;

    const rootValues = new Map<string, string>();
    const rootAttrs = new Map<string, string>();
    const target: AppearanceTarget = {
      style: {
        setProperty: (name, value) => void rootValues.set(name, value),
        removeProperty: (name) => void rootValues.delete(name),
      },
      setAttribute: (name, value) => void rootAttrs.set(name, value),
      removeAttribute: (name) => void rootAttrs.delete(name),
    };

    const stop = installAppearance({
      prefs: writable(APPEARANCE_DEFAULTS),
      theme: writable("dark"),
      platform: writable({ native_material: false }),
      modThemes: activeModThemes,
      target,
    });

    try {
      // Enable mod with both CSS and a theme.
      calls.customSnapshot = {
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [makeMod("theme-mod", 1, true, [validDark])],
      };
      await modStore.refresh();
      expect(get(activeModThemes).map((t) => t.name)).toEqual(["Midnight Mod"]);
      expect(styles.has("waylode-mod-styles")).toBe(true);
      expect(rootValues.has("--c-bg")).toBe(true);

      // Disabling the mod removes both #waylode-mod-styles and mod theme tokens.
      calls.customSnapshot = {
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [makeMod("theme-mod", 1, false, [validDark])],
      };
      await modStore.setEnabled("theme-mod", false);
      expect(get(activeModThemes)).toEqual([]);
      expect(styles.has("waylode-mod-styles")).toBe(false);
      expect(rootValues.has("--c-bg")).toBe(false);

      // Re-enable, then enter safe mode: removes both in one step.
      calls.customSnapshot = {
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [makeMod("theme-mod", 1, true, [validDark])],
      };
      await modStore.refresh();
      expect(styles.has("waylode-mod-styles")).toBe(true);
      expect(rootValues.has("--c-bg")).toBe(true);

      calls.customSnapshot = {
        safeMode: true,
        safeModeReason: "Safe mode test",
        modsDir: "/mods",
        mods: [makeMod("theme-mod", 1, false, [validDark])],
      };
      await modStore.setSafeMode(true, "Safe mode test");
      expect(get(activeModThemes)).toEqual([]);
      expect(styles.has("waylode-mod-styles")).toBe(false);
      expect(rootValues.has("--c-bg")).toBe(false);
    } finally {
      stop();
      globalThis.document = prevDocument;
    }
  });
});
