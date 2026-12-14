import { get, writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  list: [] as unknown[],
  invocations: [] as { command: string; args: unknown }[],
  fail: false,
  holds: [] as (Promise<void> | undefined)[],
  dirs: [] as string[],
  customMods: null as unknown[] | null,
}));
vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args: unknown) => {
    calls.invocations.push({ command, args });
    if (command === "cmd_mods_list") {
      const n = calls.list.length;
      calls.list.push(args);
      if (calls.holds[n]) await calls.holds[n];
      if (calls.fail) throw new Error("mods directory unreadable");
      return {
        safeMode: false,
        safeModeReason: null,
        modsDir: calls.dirs[n] ?? "/mods",
        mods: calls.customMods ?? [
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
            folderName: "m",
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
    }
    if (
      command === "cmd_mods_set_enabled" ||
      command === "cmd_mods_uninstall" ||
      command === "cmd_mods_approve_consent"
    ) {
      return {
        safeMode: false,
        safeModeReason: null,
        modsDir: "/mods",
        mods: calls.customMods ?? [],
      };
    }
    throw new Error("unexpected " + command);
  }),
}));

import { render } from "svelte/server";
import ModsSettingsSection from "../components/settings/ModsSettingsSection.svelte";
import {
  createGeneration,
  activeModPaletteCommands,
  failClosedSnapshot,
  featureChangeDetector,
  modStore,
} from "./modStore";

beforeEach(() => {
  calls.list = [];
  calls.invocations = [];
  calls.fail = false;
  calls.holds = [];
  calls.dirs = [];
  calls.customMods = null;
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

describe("folder-keyed IPC calls and duplicate-ID rendering", () => {
  it("passes folderName to cmd_mods_set_enabled, cmd_mods_uninstall, and cmd_mods_approve_consent", async () => {
    await modStore.setEnabled("theme-mod-copy", true, "abc123");
    await modStore.uninstall("theme-mod-copy");
    await modStore.approveConsent("theme-mod-copy", "abc123");

    expect(calls.invocations).toEqual([
      {
        command: "cmd_mods_set_enabled",
        args: {
          folderName: "theme-mod-copy",
          enabled: true,
          expectedSha256: "abc123",
          disabledFeatures: expect.any(Array),
        },
      },
      {
        command: "cmd_mods_uninstall",
        args: {
          folderName: "theme-mod-copy",
          disabledFeatures: expect.any(Array),
        },
      },
      {
        command: "cmd_mods_approve_consent",
        args: {
          folderName: "theme-mod-copy",
          sha256: "abc123",
          disabledFeatures: expect.any(Array),
        },
      },
    ]);
  });

  it("renders duplicate manifest.id entries in ModsSettingsSection without crashing", async () => {
    const manifest = {
      schema: "waylode-mod/1" as const,
      id: "dup-theme",
      name: "Duplicate Theme",
      version: "1.0.0",
      description: "Duplicate test mod",
      author: "tester",
      tier: 1,
      requires_features: [],
      palette_commands: [],
      slots: [],
    };
    calls.customMods = [
      {
        manifest,
        folderName: "dup-theme",
        enabled: false,
        active: false,
        contentSha256: "h1",
        needsConsent: false,
        consentReason: null,
        sanitizedCss: null,
        cssWarnings: [],
        blockedByFeatures: [],
        error: "Duplicate mod id 'dup-theme' found in multiple folders",
        installDir: "/mods/dup-theme",
      },
      {
        manifest,
        folderName: "dup-theme-copy",
        enabled: false,
        active: false,
        contentSha256: "h2",
        needsConsent: false,
        consentReason: null,
        sanitizedCss: null,
        cssWarnings: [],
        blockedByFeatures: [],
        error:
          "Mod folder 'dup-theme-copy' does not match manifest id 'dup-theme'; Duplicate mod id 'dup-theme' found in multiple folders",
        installDir: "/mods/dup-theme-copy",
      },
    ];
    await modStore.refresh();

    const { body } = render(ModsSettingsSection);
    expect(body).toContain('data-testid="mod-consent-dup-theme"');
    expect(body).toContain('data-testid="mod-consent-dup-theme-copy"');
    expect(body).toContain("Duplicate mod id 'dup-theme' found in multiple folders");
    expect(body).toContain('title="Uninstall dup-theme-copy"');
  });
});
