import { get, writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  list: [] as unknown[],
  setEnabled: [] as unknown[],
  fail: false,
  uninstallFail: false,
  holds: [] as (Promise<void> | undefined)[],
  dirs: [] as string[],
  customListResponse: null as (() => unknown) | null,
  customSetEnabledResponse: null as ((args: unknown) => unknown) | null,
}));
vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args: unknown) => {
    if (command === "cmd_mods_uninstall") {
      if (calls.uninstallFail) throw new Error("uninstall failed");
      return {
        sequence: 1,
        added: [],
        updated: [],
        removed: ["m"],
        safeModeChanged: null,
        stateError: null,
      };
    }
    if (command === "cmd_mods_set_enabled") {
      calls.setEnabled.push(args);
      if (calls.customSetEnabledResponse) return calls.customSetEnabledResponse(args);
      throw new Error("unexpected " + command);
    }
    if (command !== "cmd_mods_list") throw new Error("unexpected " + command);
    const n = calls.list.length;
    calls.list.push(args);
    if (calls.holds[n]) await calls.holds[n];
    if (calls.fail) throw new Error("mods directory unreadable");
    if (calls.customListResponse) return calls.customListResponse();
    return {
      sequence: 0,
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
  applyInjectedCss,
  createGeneration,
  activeModPaletteCommands,
  failClosedSnapshot,
  featureChangeDetector,
  modStore,
  wrapModCssInLayer,
  projectSlots,
  resetModStyleSheetsForTest,
} from "./modStore";
import { INTERNAL_ERROR_COPY, setProgrammingErrorSink } from "../ui/formatError";
import type { InstalledModView, ModsDeltaEvent, ModsSnapshot } from "./types";

beforeEach(() => {
  calls.list = [];
  calls.setEnabled = [];
  calls.fail = false;
  calls.uninstallFail = false;
  calls.holds = [];
  calls.dirs = [];
  calls.customListResponse = null;
  calls.customSetEnabledResponse = null;
  resetModStyleSheetsForTest();
});

describe("the pure parts", () => {
  it("starts uninitialized and not loading before the first refresh", () => {
    const initial = get(modStore);
    expect(initial.loading).toBe(false);
    expect(initial.initialized).toBe(false);
  });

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
    expect(snap.loading).toBe(false);
    expect(snap.initialized).toBe(true);
    expect(activeModPaletteCommands(snap)).toEqual([]);
    expect(failClosedSnapshot("plain").error).toBe("plain");
  });
  it("wraps injected mod CSS in a low-precedence @layer waylode-mod block", () => {
    const wrapped = wrapModCssInLayer("/* mod:m */\n.a { color: red }");
    expect(wrapped).toBe("@layer waylode-mod {\n/* mod:m */\n.a { color: red }\n}");
  });

  it("masks JavaScript runtime faults in failClosedSnapshot via formatError", () => {
    const recorded: Array<{ source: string; err: unknown }> = [];
    setProgrammingErrorSink((source, err) => recorded.push({ source, err }));
    try {
      const fault = new TypeError("Cannot read properties of undefined (reading 'invoke')");
      const snap = failClosedSnapshot(fault);
      expect(snap.error).toBe(INTERNAL_ERROR_COPY);
      expect(snap.loading).toBe(false);
      expect(snap.initialized).toBe(true);
      expect(recorded).toEqual([{ source: "mods", err: fault }]);
    } finally {
      setProgrammingErrorSink(null);
    }
  });

  it("projects typed button action_id to camelCase actionId and includes sidebar:footer", () => {
    const snap: ModsSnapshot = {
      sequence: 0,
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

  it("deduplicates colliding mod and command IDs in activeModPaletteCommands", () => {
    const commands = activeModPaletteCommands({
      sequence: 0,
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "dup-mod",
            name: "First Mod",
            version: "1.0.0",
            description: "",
            author: "",
            tier: 1,
            requires_features: [],
            palette_commands: [
              { id: "go", label: "First Go", action_id: "view.code" },
              { id: "go", label: "Duplicate In Same Mod", action_id: "view.work" },
              { id: "unique", label: "Unique", action_id: "view.history" },
            ],
            slots: [],
          },
          enabled: true,
          active: true,
          contentSha256: "a".repeat(64),
          needsConsent: false,
          consentReason: null,
          sanitizedCss: null,
          cssWarnings: [],
          blockedByFeatures: [],
          error: null,
          installDir: "/mods/dup-mod",
        },
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "dup-mod",
            name: "Colliding Mod",
            version: "2.0.0",
            description: "",
            author: "",
            tier: 1,
            requires_features: [],
            palette_commands: [{ id: "go", label: "Colliding Go", action_id: "view.work" }],
            slots: [],
          },
          enabled: true,
          active: true,
          contentSha256: "b".repeat(64),
          needsConsent: false,
          consentReason: null,
          sanitizedCss: null,
          cssWarnings: [],
          blockedByFeatures: [],
          error: null,
          installDir: "/mods/dup-mod-copy",
        },
      ],
    });
    expect(commands.map((c) => c.id)).toEqual(["dup-mod:go", "dup-mod:unique"]);
    expect(commands[0].label).toBe("First Go");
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

  it("sets loading true while refresh is in flight and clears it only when the newest refresh settles", async () => {
    let releaseFirst: () => void = () => {};
    let releaseSecond: () => void = () => {};
    calls.holds[0] = new Promise<void>((resolve) => {
      releaseFirst = resolve;
    });
    calls.holds[1] = new Promise<void>((resolve) => {
      releaseSecond = resolve;
    });
    calls.dirs = ["/first", "/second"];

    const first = modStore.refresh();
    expect(get(modStore).loading).toBe(true);

    const second = modStore.refresh();
    expect(get(modStore).loading).toBe(true);

    // First (stale) refresh resolves while second is still in flight: loading stays true.
    releaseFirst();
    await first;
    expect(get(modStore).loading).toBe(true);

    // Second (current) refresh resolves: loading clears and initialized is true.
    releaseSecond();
    const settled = await second;
    expect(settled.loading).toBe(false);
    expect(settled.initialized).toBe(true);
    expect(get(modStore).loading).toBe(false);
    expect(get(modStore).initialized).toBe(true);
    expect(get(modStore).modsDir).toBe("/second");
  });

  it("clears loading when a superseding mutation rejects", async () => {
    let releaseRefresh: () => void = () => {};
    calls.holds[0] = new Promise<void>((resolve) => {
      releaseRefresh = resolve;
    });
    const pendingRefresh = modStore.refresh();
    expect(get(modStore).loading).toBe(true);

    calls.uninstallFail = true;
    await expect(modStore.uninstall("m")).rejects.toThrow("uninstall failed");
    expect(get(modStore).loading).toBe(false);

    releaseRefresh();
    await pendingRefresh;
    expect(get(modStore).loading).toBe(false);
  });
});

function makeMod(
  id: string,
  opts: { active?: boolean; enabled?: boolean; sha?: string; css?: string | null } = {},
): InstalledModView {
  return {
    manifest: {
      schema: "waylode-mod/1",
      id,
      name: id.toUpperCase(),
      version: "1.0.0",
      description: "",
      author: "",
      tier: 1,
      requires_features: [],
      css_file: "theme.css",
      palette_commands: [],
      slots: [],
    },
    enabled: opts.enabled ?? true,
    active: opts.active ?? true,
    contentSha256: opts.sha ?? `sha-${id}`,
    needsConsent: false,
    consentReason: null,
    sanitizedCss: opts.css === undefined ? `[data-waylode-moddable="true"] .${id} { color: red }` : opts.css,
    cssBytes: 32,
    cssWarnings: [],
    blockedByFeatures: [],
    error: null,
    installDir: `/mods/${id}`,
  };
}

describe("per-mod CSSStyleSheet isolation in document.adoptedStyleSheets", () => {
  class FakeCSSStyleSheet {
    cssText = "";
    replaceSyncCalls: string[] = [];
    replaceSync(text: string) {
      this.cssText = text;
      this.replaceSyncCalls.push(text);
    }
  }

  function installFakeAdoptedDom() {
    const hostSheet = new FakeCSSStyleSheet();
    hostSheet.cssText = "/* host */";
    const fakeDocument = {
      adoptedStyleSheets: [hostSheet] as FakeCSSStyleSheet[],
      getElementById: () => null,
      head: null,
    };
    const prevDocument = globalThis.document;
    const prevSheet = globalThis.CSSStyleSheet;
    (globalThis as Record<string, unknown>).document = fakeDocument;
    (globalThis as Record<string, unknown>).CSSStyleSheet = FakeCSSStyleSheet;
    return {
      hostSheet,
      fakeDocument,
      restore() {
        resetModStyleSheetsForTest();
        if (prevDocument === undefined) {
          delete (globalThis as Record<string, unknown>).document;
        } else {
          (globalThis as Record<string, unknown>).document = prevDocument;
        }
        if (prevSheet === undefined) {
          delete (globalThis as Record<string, unknown>).CSSStyleSheet;
        } else {
          (globalThis as Record<string, unknown>).CSSStyleSheet = prevSheet;
        }
      },
    };
  }

  it("toggling one active mod creates or removes only its CSSStyleSheet without calling replaceSync on unchanged active mods", () => {
    const dom = installFakeAdoptedDom();
    try {
      const modA = makeMod("alpha", { sha: "sha-a-1", css: ".alpha { color: red }" });
      const modB = makeMod("beta", { sha: "sha-b-1", css: ".beta { color: blue }" });

      // Initial activation of both mods
      applyInjectedCss({
        sequence: 1,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [modA, modB],
      });
      expect(dom.fakeDocument.adoptedStyleSheets.length).toBe(3); // host + alpha + beta
      const sheetA = dom.fakeDocument.adoptedStyleSheets[1];
      const sheetB = dom.fakeDocument.adoptedStyleSheets[2];
      expect(sheetA.replaceSyncCalls).toEqual([wrapModCssInLayer(".alpha { color: red }")]);
      expect(sheetB.replaceSyncCalls).toEqual([wrapModCssInLayer(".beta { color: blue }")]);

      // Disable beta: only beta's sheet is removed; alpha's sheet is untouched and replaceSync is NOT called
      applyInjectedCss({
        sequence: 2,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [modA, makeMod("beta", { active: false, enabled: false, sha: "sha-b-1", css: ".beta { color: blue }" })],
      });
      expect(dom.fakeDocument.adoptedStyleSheets).toEqual([dom.hostSheet, sheetA]);
      expect(sheetA.replaceSyncCalls.length).toBe(1);

      // Re-enable beta: new sheet created for beta only; alpha's sheet still has replaceSync called once
      applyInjectedCss({
        sequence: 3,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [modA, modB],
      });
      expect(dom.fakeDocument.adoptedStyleSheets.length).toBe(3);
      expect(dom.fakeDocument.adoptedStyleSheets[1]).toBe(sheetA);
      expect(sheetA.replaceSyncCalls.length).toBe(1);
      const sheetB2 = dom.fakeDocument.adoptedStyleSheets[2];
      expect(sheetB2.replaceSyncCalls).toEqual([wrapModCssInLayer(".beta { color: blue }")]);

      // Edit beta (new contentSha256): replaceSync called ONLY on beta's sheet
      applyInjectedCss({
        sequence: 4,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [modA, makeMod("beta", { sha: "sha-b-2", css: ".beta { color: green }" })],
      });
      expect(dom.fakeDocument.adoptedStyleSheets[1]).toBe(sheetA);
      expect(dom.fakeDocument.adoptedStyleSheets[2]).toBe(sheetB2);
      expect(sheetA.replaceSyncCalls.length).toBe(1);
      expect(sheetB2.replaceSyncCalls).toEqual([wrapModCssInLayer(".beta { color: blue }"), wrapModCssInLayer(".beta { color: green }")]);

      // Safe mode removes all mod sheets while preserving host sheets
      applyInjectedCss({
        sequence: 5,
        safeMode: true,
        safeModeReason: "Manual",
        modsDir: "/mods",
        mods: [modA, modB],
      });
      expect(dom.fakeDocument.adoptedStyleSheets).toEqual([dom.hostSheet]);
    } finally {
      dom.restore();
    }
  });

  it("falls back to per-mod <style> elements when constructable CSSStyleSheet is unavailable", () => {
    const appended: Array<{ attrs: Record<string, string>; textContent: string; isConnected: boolean; remove: () => void; setAttribute: (k: string, v: string) => void }> = [];
    const fakeHead = {
      appendChild(el: (typeof appended)[number]) {
        el.isConnected = true;
        if (!appended.includes(el)) appended.push(el);
        return el;
      },
    };
    const fakeDocument = {
      adoptedStyleSheets: undefined,
      head: fakeHead,
      getElementById: () => null,
      createElement: () => {
        const el = {
          attrs: {} as Record<string, string>,
          textContent: "",
          isConnected: false,
          setAttribute(k: string, v: string) {
            this.attrs[k] = v;
          },
          remove() {
            this.isConnected = false;
            const idx = appended.indexOf(this);
            if (idx >= 0) appended.splice(idx, 1);
          },
        };
        return el;
      },
    };
    const prevDocument = globalThis.document;
    const prevSheet = globalThis.CSSStyleSheet;
    (globalThis as Record<string, unknown>).document = fakeDocument;
    delete (globalThis as Record<string, unknown>).CSSStyleSheet;

    try {
      const modA = makeMod("alpha", { sha: "a1", css: ".a { color: red }" });
      const modB = makeMod("beta", { sha: "b1", css: ".b { color: blue }" });
      applyInjectedCss({
        sequence: 1,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [modA, modB],
      });
      expect(appended.map((e) => e.attrs["data-waylode-mod-id"])).toEqual(["alpha", "beta"]);
      const elA = appended[0];

      // Disable beta: only beta's <style> element is removed; alpha's remains untouched
      applyInjectedCss({
        sequence: 2,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [modA, makeMod("beta", { active: false, enabled: false, sha: "b1" })],
      });
      expect(appended).toEqual([elA]);
    } finally {
      resetModStyleSheetsForTest();
      if (prevDocument === undefined) {
        delete (globalThis as Record<string, unknown>).document;
      } else {
        (globalThis as Record<string, unknown>).document = prevDocument;
      }
      if (prevSheet === undefined) {
        delete (globalThis as Record<string, unknown>).CSSStyleSheet;
      } else {
        (globalThis as Record<string, unknown>).CSSStyleSheet = prevSheet;
      }
    }
  });
});

describe("delta IPC sequencing and gap recovery", () => {
  it("applies monotonic deltas incrementally, ignores duplicates, and recovers from sequence gaps via cmd_mods_list", async () => {
    const modA = makeMod("alpha", { sha: "a1", active: true, enabled: true });
    const modB = makeMod("beta", { sha: "b1", active: false, enabled: false });
    calls.customListResponse = () => ({
      sequence: 1,
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [modA, modB],
    });

    await modStore.refresh();
    expect(calls.list.length).toBe(1);
    expect(get(modStore).sequence).toBe(1);

    // Apply next sequential delta (sequence 2): beta becomes active
    const delta2: ModsDeltaEvent = {
      sequence: 2,
      added: [],
      updated: [makeMod("beta", { sha: "b1", active: true, enabled: true })],
      removed: [],
      safeModeChanged: null,
      stateError: null,
    };
    await modStore.applyDelta(delta2);
    expect(calls.list.length).toBe(1); // no full reload!
    expect(get(modStore).sequence).toBe(2);
    expect(get(modStore).mods.find((m) => m.manifest.id === "beta")?.active).toBe(true);

    // Duplicate delivery of sequence 2 is an idempotent no-op
    await modStore.applyDelta(delta2);
    expect(calls.list.length).toBe(1);
    expect(get(modStore).sequence).toBe(2);

    // Sequence gap (2 -> 5): falls back to cmd_mods_list
    calls.customListResponse = () => ({
      sequence: 5,
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [modA],
    });
    const gapDelta: ModsDeltaEvent = {
      sequence: 5,
      added: [],
      updated: [],
      removed: ["beta"],
      safeModeChanged: null,
      stateError: null,
    };
    await modStore.applyDelta(gapDelta);
    expect(calls.list.length).toBe(2);
    expect(get(modStore).sequence).toBe(5);
    expect(get(modStore).mods.map((m) => m.manifest.id)).toEqual(["alpha"]);
  });
});
