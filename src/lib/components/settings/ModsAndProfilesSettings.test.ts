import { beforeEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { render } from "svelte/server";
import type { InstalledModView, ModsState } from "../../mods/types";
import { INTERNAL_ERROR_COPY, setProgrammingErrorSink } from "../../ui/formatError";
import { DEFAULT_INTERFACE_PREFS } from "../../stores/interfaceStore";

const mockModStore = vi.hoisted(() => {
  const initial: ModsState = {
    safeMode: false,
    safeModeReason: null,
    modsDir: "",
    mods: [],
    loading: false,
    initialized: false,
  };
  return {
    initial,
    store: null as ReturnType<typeof writable<ModsState>> | null,
  };
});

vi.mock("../../mods/modStore", () => {
  const store = writable<ModsState>(mockModStore.initial);
  mockModStore.store = store;
  return {
    modStore: {
      subscribe: store.subscribe,
      refresh: vi.fn(async () => mockModStore.initial),
      install: vi.fn(async () => mockModStore.initial),
      setEnabled: vi.fn(async () => mockModStore.initial),
      uninstall: vi.fn(async () => mockModStore.initial),
      setSafeMode: vi.fn(async () => mockModStore.initial),
    },
    exportToolsConfig: vi.fn(async () => ({})),
    importToolsConfig: vi.fn(async () => undefined),
  };
});

import ModsSettingsSection from "./ModsSettingsSection.svelte";
import ProfilesSettingsSection from "./ProfilesSettingsSection.svelte";
import {
  createModsSettingsController,
  type ModsSettingsStoreApi,
} from "./modsSettingsController";
import {
  INVALID_JSON_MESSAGE,
  INVALID_TOOLS_JSON_OBJECT_MESSAGE,
  createProfilesSettingsController,
  profilesBusy,
} from "./profilesSettingsController";

function sampleMod(): InstalledModView {
  return {
    manifest: {
      schema: "waylode-mod/1",
      id: "demo-mod",
      name: "Demo Mod",
      version: "1.0.0",
      description: "Example mod",
      author: "Waylode",
      tier: 1,
      requires_features: [],
      palette_commands: [],
      slots: [],
    },
    enabled: false,
    active: false,
    contentSha256: "abc123",
    needsConsent: false,
    consentReason: null,
    sanitizedCss: null,
    cssBytes: null,
    cssWarnings: [],
    blockedByFeatures: [],
    error: null,
    installDir: "/mods/demo-mod",
  };
}

function sampleModsState(mods: InstalledModView[] = [sampleMod()]): ModsState {
  return {
    safeMode: false,
    safeModeReason: null,
    modsDir: "/mods",
    mods,
    loading: false,
    initialized: true,
  };
}

function makeModsHarness(storeOverrides: Partial<ModsSettingsStoreApi> = {}) {
  let busy = false;
  let feedback: string | null = null;
  let error: string | null = null;
  let clearedInstallSource = false;

  const store: ModsSettingsStoreApi = {
    refresh: vi.fn(async () => sampleModsState()),
    install: vi.fn(async () => sampleModsState()),
    setEnabled: vi.fn(async () => sampleModsState()),
    uninstall: vi.fn(async () => sampleModsState([])),
    setSafeMode: vi.fn(async () => sampleModsState()),
    ...storeOverrides,
  };
  const confirm = vi.fn(async () => true);
  const controller = createModsSettingsController({
    store,
    confirm,
    state: {
      getBusy: () => busy,
      setBusy: (v) => {
        busy = v;
      },
      setFeedback: (v) => {
        feedback = v;
      },
      setError: (v) => {
        error = v;
      },
      clearInstallSource: () => {
        clearedInstallSource = true;
      },
    },
  });

  return {
    controller,
    store,
    confirm,
    get busy() {
      return busy;
    },
    get feedback() {
      return feedback;
    },
    get error() {
      return error;
    },
    get clearedInstallSource() {
      return clearedInstallSource;
    },
  };
}

function makeProfilesHarness(options: {
  busyStore?: ReturnType<typeof writable<boolean>>;
  featureSave?: (disabled: readonly string[]) => Promise<boolean>;
  exportToolsConfig?: () => Promise<Record<string, unknown>>;
  importToolsConfig?: (payload: Record<string, unknown>) => Promise<unknown>;
} = {}) {
  const busyStore = options.busyStore ?? writable(false);
  let exportedJson = "";
  let status: string | null = null;
  let error: string | null = null;
  let prefs = { ...DEFAULT_INTERFACE_PREFS };
  const appliedPatches: Array<Partial<typeof prefs>> = [];
  const savedProfiles: unknown[] = [];

  const featureSave = vi.fn(options.featureSave ?? (async () => true));
  const exportTools = vi.fn(options.exportToolsConfig ?? (async () => ({ schema: "waylode-tools-export/1" })));
  const importTools = vi.fn(options.importToolsConfig ?? (async () => undefined));

  const controller = createProfilesSettingsController({
    busyStore,
    featureStore: {
      getState: () => ({ disabled: [], error: null }),
      save: featureSave,
    },
    interfaceStore: {
      getPrefs: () => prefs,
      applySettingsPatch: (patch) => {
        appliedPatches.push(patch);
        prefs = { ...prefs, ...patch };
      },
      saveProfile: (profile) => {
        savedProfiles.push(profile);
      },
    },
    toolsConfig: {
      exportToolsConfig: exportTools,
      importToolsConfig: importTools,
    },
    state: {
      setExportedJson: (v) => {
        exportedJson = v;
      },
      setStatus: (v) => {
        status = v;
      },
      setError: (v) => {
        error = v;
      },
    },
    now: () => 1700000000000,
  });

  return {
    controller,
    busyStore,
    featureSave,
    exportTools,
    importTools,
    appliedPatches,
    savedProfiles,
    get exportedJson() {
      return exportedJson;
    },
    get status() {
      return status;
    },
    get error() {
      return error;
    },
  };
}

beforeEach(() => {
  profilesBusy.set(false);
  mockModStore.store?.set({
    safeMode: false,
    safeModeReason: null,
    modsDir: "",
    mods: [],
    loading: false,
    initialized: false,
  });
});

describe("ModsSettingsSection", () => {
  it("renders a loading card instead of flashing the empty state before initialization", () => {
    const { body } = render(ModsSettingsSection);
    expect(body).toContain("Loading mods…");
    expect(body).toContain('role="status"');
    expect(body).not.toContain("No mods installed yet.");
  });

  it("disables and spins the Refresh button while loading", () => {
    mockModStore.store?.set({
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [],
      loading: true,
      initialized: false,
    });
    const { body } = render(ModsSettingsSection);
    expect(body).toMatch(/<button[^>]*disabled[^>]*title="Refresh mods directory"/s);
    expect(body).toContain("animate-spin");
  });

  it("renders the empty state once initialized with no mods", () => {
    mockModStore.store?.set({
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [],
      loading: false,
      initialized: true,
    });
    const { body } = render(ModsSettingsSection);
    expect(body).toContain("No mods installed yet.");
    expect(body).not.toContain("Loading mods…");
  });

  it("renders an accessible aria-label on the uninstall icon button", () => {
    mockModStore.store?.set({
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [sampleMod()],
      loading: false,
      initialized: true,
    });
    const { body } = render(ModsSettingsSection);
    expect(body).toContain('aria-label="Uninstall Demo Mod"');
    expect(body).toContain('title="Uninstall Demo Mod"');
  });
});

describe("ModsSettingsController", () => {
  it("does not call modStore.uninstall when destructive confirmation is cancelled and clears busy", async () => {
    const h = makeModsHarness();
    h.confirm.mockResolvedValueOnce(false);

    await h.controller.uninstallMod(sampleMod());

    expect(h.confirm).toHaveBeenCalledWith(
      expect.objectContaining({
        title: 'Uninstall "Demo Mod"?',
        confirmLabel: "Uninstall",
        destructive: true,
      }),
    );
    expect(h.store.uninstall).not.toHaveBeenCalled();
    expect(h.busy).toBe(false);
    expect(h.error).toBeNull();
    expect(h.feedback).toBeNull();
  });

  it("clears busy and formats runtime faults when uninstallMod rejects", async () => {
    const recorded: Array<{ source: string; err: unknown }> = [];
    setProgrammingErrorSink((source, err) => recorded.push({ source, err }));
    try {
      const fault = new TypeError("uninstall crash");
      const h = makeModsHarness({
        uninstall: vi.fn(async () => {
          throw fault;
        }),
      });

      await h.controller.uninstallMod(sampleMod());

      expect(h.store.uninstall).toHaveBeenCalledWith("demo-mod");
      expect(h.busy).toBe(false);
      expect(h.error).toBe(INTERNAL_ERROR_COPY);
      expect(recorded).toEqual([{ source: "mods", err: fault }]);

      // Subsequent actions are not locked after rejection.
      await h.controller.disableMod(sampleMod());
      expect(h.store.setEnabled).toHaveBeenCalledWith("demo-mod", false);
    } finally {
      setProgrammingErrorSink(null);
    }
  });

  it("formats errors via formatError and resets busy across every Mods async handler", async () => {
    const recorded: Array<{ source: string; err: unknown }> = [];
    setProgrammingErrorSink((source, err) => recorded.push({ source, err }));
    try {
      const cases: Array<{
        name: string;
        override: (err: Error) => Partial<ModsSettingsStoreApi>;
        run: (c: ReturnType<typeof createModsSettingsController>) => Promise<void>;
      }> = [
        {
          name: "install",
          override: (err) => ({
            install: vi.fn(async () => {
              throw err;
            }),
          }),
          run: (c) => c.install("/tmp/demo-mod"),
        },
        {
          name: "enableShown",
          override: (err) => ({
            setEnabled: vi.fn(async () => {
              throw err;
            }),
          }),
          run: (c) => c.enableShown(sampleMod()),
        },
        {
          name: "disableMod",
          override: (err) => ({
            setEnabled: vi.fn(async () => {
              throw err;
            }),
          }),
          run: (c) => c.disableMod(sampleMod()),
        },
        {
          name: "uninstallMod",
          override: (err) => ({
            uninstall: vi.fn(async () => {
              throw err;
            }),
          }),
          run: (c) => c.uninstallMod(sampleMod()),
        },
        {
          name: "toggleSafeMode",
          override: (err) => ({
            setSafeMode: vi.fn(async () => {
              throw err;
            }),
          }),
          run: (c) => c.toggleSafeMode(true),
        },
      ];

      for (const tc of cases) {
        const fault = new TypeError(`${tc.name} runtime fault`);
        const h = makeModsHarness(tc.override(fault));
        await tc.run(h.controller);
        expect(h.error, `${tc.name} should mask runtime fault`).toBe(INTERNAL_ERROR_COPY);
        expect(h.busy, `${tc.name} should clear busy in finally`).toBe(false);
      }
      expect(recorded.length).toBe(cases.length);
      expect(recorded.every((r) => r.source === "mods")).toBe(true);
    } finally {
      setProgrammingErrorSink(null);
    }
  });
});

describe("ProfilesSettingsSection", () => {
  it("renders presets and portable profile cards cleanly", () => {
    const presets = render(ProfilesSettingsSection, { props: { part: "presets" } }).body;
    expect(presets).toContain("Workspace Presets");

    const portable = render(ProfilesSettingsSection, { props: { part: "portable" } }).body;
    expect(portable).toContain("Portable Profile Export &amp; Import");
    expect(portable).toContain("Export UI Profile");
    expect(portable).toContain("Export tools.json");
    expect(portable).toContain("Import UI Profile");
    expect(portable).toContain("Import tools.json");
  });

  it("disables buttons across both presets and portable cards when shared profilesBusy is true", () => {
    profilesBusy.set(true);
    const presets = render(ProfilesSettingsSection, { props: { part: "presets" } }).body;
    const portable = render(ProfilesSettingsSection, { props: { part: "portable" } }).body;

    expect(presets).toMatch(/<button[^>]*disabled[^>]*>[\s\S]*?Full Agentic/s);
    expect(portable).toMatch(/<button[^>]*disabled[^>]*>[\s\S]*?Export UI Profile/s);
    expect(portable).toMatch(/<button[^>]*disabled[^>]*>[\s\S]*?Export tools\.json/s);
  });
});

describe("ProfilesSettingsController", () => {
  it("reports malformed JSON as a validation error without recording a Diagnostics fault", async () => {
    const recorded: Array<{ source: string; err: unknown }> = [];
    setProgrammingErrorSink((source, err) => recorded.push({ source, err }));
    try {
      const h = makeProfilesHarness();

      await h.controller.importProfile('{"schema":');
      expect(h.error).toBe(INVALID_JSON_MESSAGE);
      expect(h.error).not.toBe(INTERNAL_ERROR_COPY);
      expect(get(h.busyStore)).toBe(false);

      await h.controller.handleImportTools('{"tools":');
      expect(h.error).toBe(INVALID_JSON_MESSAGE);
      expect(h.error).not.toBe(INTERNAL_ERROR_COPY);
      expect(h.importTools).not.toHaveBeenCalled();
      expect(get(h.busyStore)).toBe(false);

      await h.controller.handleImportTools("[1, 2, 3]");
      expect(h.error).toBe(INVALID_TOOLS_JSON_OBJECT_MESSAGE);
      expect(h.importTools).not.toHaveBeenCalled();
      expect(get(h.busyStore)).toBe(false);

      expect(recorded).toEqual([]);
    } finally {
      setProgrammingErrorSink(null);
    }
  });

  it("prevents concurrent preset application and profile import across separate card instances", async () => {
    const sharedBusy = writable(false);
    let releasePresetSave: (ok: boolean) => void = () => {};
    const presetsCard = makeProfilesHarness({
      busyStore: sharedBusy,
      featureSave: () =>
        new Promise<boolean>((resolve) => {
          releasePresetSave = resolve;
        }),
    });
    const portableCard = makeProfilesHarness({
      busyStore: sharedBusy,
    });

    const presetPromise = presetsCard.controller.applyPreset("pure-git");
    expect(get(sharedBusy)).toBe(true);

    const validProfile = JSON.stringify({
      schema: "waylode-profile/1",
      name: "Imported",
      settings: { density: "compact" },
    });
    // Blocked while the presets card is still saving features.
    await portableCard.controller.importProfile(validProfile);
    expect(portableCard.appliedPatches).toEqual([]);

    releasePresetSave(true);
    await presetPromise;
    expect(get(sharedBusy)).toBe(false);
    expect(presetsCard.status).toContain("Pure Git");

    // Once released, the portable card can import normally.
    await portableCard.controller.importProfile(validProfile);
    expect(portableCard.appliedPatches).toEqual([{ density: "compact" }]);
  });

  it("formats unexpected post-parse runtime faults via formatError and clears busy across every Profiles async handler", async () => {
    const recorded: Array<{ source: string; err: unknown }> = [];
    setProgrammingErrorSink((source, err) => recorded.push({ source, err }));
    try {
      const validProfile = JSON.stringify({
        schema: "waylode-profile/1",
        name: "My Profile",
        settings: { disabledFeatures: ["view:mavi"] },
      });

      const cases: Array<{
        name: string;
        harness: (err: Error) => ReturnType<typeof makeProfilesHarness>;
        run: (c: ReturnType<typeof createProfilesSettingsController>) => Promise<void>;
      }> = [
        {
          name: "applyPreset",
          harness: (err) =>
            makeProfilesHarness({
              featureSave: async () => {
                throw err;
              },
            }),
          run: (c) => c.applyPreset("pure-git"),
        },
        {
          name: "importProfile",
          harness: (err) =>
            makeProfilesHarness({
              featureSave: async () => {
                throw err;
              },
            }),
          run: (c) => c.importProfile(validProfile),
        },
        {
          name: "handleExportTools",
          harness: (err) =>
            makeProfilesHarness({
              exportToolsConfig: async () => {
                throw err;
              },
            }),
          run: (c) => c.handleExportTools(),
        },
        {
          name: "handleImportTools",
          harness: (err) =>
            makeProfilesHarness({
              importToolsConfig: async () => {
                throw err;
              },
            }),
          run: (c) => c.handleImportTools('{"schema":"waylode-tools-export/1"}'),
        },
      ];

      for (const tc of cases) {
        const fault = new TypeError(`${tc.name} runtime fault`);
        const h = tc.harness(fault);
        await tc.run(h.controller);
        expect(h.error, `${tc.name} should mask runtime fault`).toBe(INTERNAL_ERROR_COPY);
        expect(get(h.busyStore), `${tc.name} should clear busy in finally`).toBe(false);
      }
      expect(recorded.length).toBe(cases.length);
      expect(recorded.every((r) => r.source === "profiles")).toBe(true);
    } finally {
      setProgrammingErrorSink(null);
    }
  });
});
