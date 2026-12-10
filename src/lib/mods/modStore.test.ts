import { get, writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  list: [] as unknown[],
  setEnabled: [] as unknown[],
  fail: false,
  holds: [] as (Promise<void> | undefined)[],
  toggleHold: undefined as Promise<void> | undefined,
  dirs: [] as string[],
  rev: 0,
  css: ".a { color: red }",
}));
vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args: unknown) => {
    if (command === "cmd_mods_set_enabled") {
      calls.setEnabled.push(args);
      if (calls.toggleHold) await calls.toggleHold;
      calls.rev += 1;
      return {
        revision: calls.rev,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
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
            sanitizedCss: calls.css,
            cssWarnings: [],
            blockedByFeatures: [],
            error: null,
            installDir: "/mods/m",
          },
        ],
      };
    }
    if (command !== "cmd_mods_list") throw new Error("unexpected " + command);
    const n = calls.list.length;
    calls.list.push(args);
    if (calls.holds[n]) await calls.holds[n];
    if (calls.fail) throw new Error("mods directory unreadable");
    calls.rev += 1;
    return {
      revision: calls.rev,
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
          sanitizedCss: calls.css,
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
  createModStore,
  activeModPaletteCommands,
  failClosedSnapshot,
  featureChangeDetector,
  modStore,
  resetInjectedCssCache,
} from "./modStore";

beforeEach(() => {
  calls.list = [];
  calls.setEnabled = [];
  calls.fail = false;
  calls.holds = [];
  calls.toggleHold = undefined;
  calls.dirs = [];
  calls.css = ".a { color: red }";
  resetInjectedCssCache();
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

describe("revision suppression and diffed CSS injection", () => {
  it("ignores stale or already-adopted change events after toggling a mod", async () => {
    const store = createModStore();
    const initial = await store.refresh();
    expect(calls.list.length).toBe(1);

    const toggled = await store.setEnabled("m", true, "x");
    expect(toggled.revision).toBeGreaterThan(initial.revision);
    expect(calls.setEnabled.length).toBe(1);

    // Event carrying the same or older revision does not trigger cmd_mods_list.
    expect(store.handleChangedEvent({ revision: toggled.revision })).toBe(false);
    expect(store.handleChangedEvent({ revision: initial.revision })).toBe(false);
    expect(calls.list.length).toBe(1);

    // Event carrying a newer revision (e.g. from ModWatcher) triggers one refresh.
    expect(store.handleChangedEvent({ revision: toggled.revision + 1 })).toBe(true);
    await vi.waitFor(() => expect(calls.list.length).toBe(2));
  });

  it("defers change events arriving while a toggle is in flight and skips refresh if adopted", async () => {
    const store = createModStore();
    let releaseToggle: () => void = () => {};
    calls.toggleHold = new Promise<void>((resolve) => {
      releaseToggle = resolve;
    });

    const expectedRev = calls.rev + 1;
    const togglePromise = store.setEnabled("m", true, "x");
    // Backend emitted waylode:mods-changed before the invoke response resolved.
    expect(store.handleChangedEvent({ revision: expectedRev })).toBe(false);
    expect(calls.list.length).toBe(0);

    releaseToggle();
    const adopted = await togglePromise;
    expect(adopted.revision).toBe(expectedRev);
    // Still zero redundant cmd_mods_list calls after the toggle resolves.
    expect(calls.list.length).toBe(0);
  });

  it("skips rewriting styleEl.textContent when active CSS is unchanged", () => {
    let writes = 0;
    let currentText = "";
    let mounted = false;

    const fakeStyleEl = {
      id: "",
      get textContent() {
        return currentText;
      },
      set textContent(val: string) {
        writes += 1;
        currentText = val;
      },
      remove() {
        mounted = false;
      },
    };

    const origDocument = globalThis.document;
    vi.stubGlobal("document", {
      getElementById: (id: string) => (mounted && id === "waylode-mod-styles" ? fakeStyleEl : null),
      createElement: () => fakeStyleEl,
      head: {
        appendChild: () => {
          mounted = true;
        },
      },
    });

    try {
      const makeSnap = (css: string, active = true) => ({
        revision: 1,
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [
          {
            manifest: {
              schema: "waylode-mod/1" as const,
              id: "theme",
              name: "Theme",
              version: "1.0.0",
              description: "",
              author: "",
              tier: 1,
              requires_features: [],
              palette_commands: [],
              slots: [],
            },
            enabled: active,
            active,
            contentSha256: "abc",
            needsConsent: false,
            consentReason: null,
            sanitizedCss: css,
            cssWarnings: [],
            blockedByFeatures: [],
            error: null,
            installDir: "/mods/theme",
          },
        ],
      });

      expect(applyInjectedCss(makeSnap(".a { color: red }"))).toBe(true);
      expect(writes).toBe(1);

      // Same CSS again: no DOM write.
      expect(applyInjectedCss(makeSnap(".a { color: red }"))).toBe(false);
      expect(writes).toBe(1);

      // Different CSS: writes once.
      expect(applyInjectedCss(makeSnap(".a { color: blue }"))).toBe(true);
      expect(writes).toBe(2);

      // Disabling removes the style element and resets the cache so re-enabling writes again.
      expect(applyInjectedCss(makeSnap(".a { color: blue }", false))).toBe(false);
      expect(mounted).toBe(false);
      expect(applyInjectedCss(makeSnap(".a { color: blue }", true))).toBe(true);
      expect(writes).toBe(3);
    } finally {
      vi.stubGlobal("document", origDocument);
    }
  });
});
