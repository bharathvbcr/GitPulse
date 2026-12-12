import { get, writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  list: [] as unknown[],
  fail: false,
  uninstallFail: false,
  holds: [] as (Promise<void> | undefined)[],
  dirs: [] as string[],
}));
vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args: unknown) => {
    if (command === "cmd_mods_uninstall") {
      if (calls.uninstallFail) throw new Error("uninstall failed");
      return {
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: [],
      };
    }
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
  createModStore,
  activeModPaletteCommands,
  failClosedSnapshot,
  featureChangeDetector,
  modStore,
} from "./modStore";
import { INTERNAL_ERROR_COPY, setProgrammingErrorSink } from "../ui/formatError";

beforeEach(() => {
  calls.list = [];
  calls.fail = false;
  calls.uninstallFail = false;
  calls.holds = [];
  calls.dirs = [];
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

  it("clears loading when a superseding mutation rejects after initialization", async () => {
    let releaseRefresh: () => void = () => {};
    calls.holds[0] = new Promise<void>((resolve) => {
      releaseRefresh = resolve;
    });
    const pendingRefresh = modStore.refresh();
    expect(get(modStore).loading).toBe(true);

    calls.uninstallFail = true;
    await expect(modStore.uninstall("m")).rejects.toThrow("uninstall failed");
    expect(get(modStore).loading).toBe(false);
    expect(get(modStore).initialized).toBe(true);

    releaseRefresh();
    await pendingRefresh;
    expect(get(modStore).loading).toBe(false);
  });

  it("restarts refresh and settles initialization when a superseding mutation rejects before initial load completes", async () => {
    const freshStore = createModStore();
    let releaseInitial: () => void = () => {};
    calls.holds[0] = new Promise<void>((resolve) => {
      releaseInitial = resolve;
    });
    calls.dirs = ["/stale-initial", "/recovered"];

    const initialRefresh = freshStore.refresh();
    expect(get(freshStore).loading).toBe(true);
    expect(get(freshStore).initialized).toBe(false);

    calls.uninstallFail = true;
    await expect(freshStore.uninstall("m")).rejects.toThrow("uninstall failed");

    // The recovery refresh settles initialized=true and loading=false with disk state.
    await vi.waitFor(() => {
      const snap = get(freshStore);
      expect(snap.initialized).toBe(true);
      expect(snap.loading).toBe(false);
      expect(snap.modsDir).toBe("/recovered");
    });

    // Releasing the discarded initial refresh cannot overwrite the recovered snapshot.
    releaseInitial();
    await initialRefresh;
    expect(get(freshStore).modsDir).toBe("/recovered");
    expect(get(freshStore).initialized).toBe(true);
    expect(get(freshStore).loading).toBe(false);
  });
});
