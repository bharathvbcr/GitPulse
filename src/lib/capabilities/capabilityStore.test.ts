import { describe, expect, it, vi } from "vitest";
import {
  CAPABILITY_BY_ID,
  CAPABILITY_REGISTRY,
  PINNED_CAPABILITY_IDS,
  clampCapabilityState,
} from "./registry";
import {
  capabilitiesFromInterfacePrefs,
  capabilitiesFromLegacyDisabled,
  legacyDisabledFromCapabilities,
  mergeCapabilityMaps,
  mergeCapabilityState,
} from "./migration";
import {
  CAPABILITIES_CACHE_KEY,
  CAPABILITY_DISABLED_REASON,
  CAPABILITY_HIDDEN_REASON,
  capabilityStateOf,
  capabilityVisibilityReason,
  createCapabilityStore,
  isCapabilityEnabled,
  isCapabilityVisible,
  visibleSectionsForCapabilities,
  visibleViewNavForCapabilities,
  type CapabilitiesView,
} from "./capabilityStore";
import { get } from "svelte/store";
import type { StorageLike } from "../repos/persist";

function memoryStorage(initial: Record<string, string> = {}): StorageLike & {
  dump: () => Record<string, string>;
} {
  const data = new Map(Object.entries(initial));
  return {
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
    removeItem: (key) => {
      data.delete(key);
    },
    dump: () => Object.fromEntries(data.entries()),
  };
}

describe("capability clamping and migration", () => {
  it("enforces deterministic merge precedence: disabled > hidden > enabled", () => {
    expect(mergeCapabilityState("view:insights", "enabled", "hidden")).toBe("hidden");
    expect(mergeCapabilityState("view:insights", "hidden", "enabled")).toBe("hidden");
    expect(mergeCapabilityState("view:insights", "hidden", "disabled")).toBe("disabled");
    expect(mergeCapabilityState("view:insights", "disabled", "hidden")).toBe("disabled");
    expect(mergeCapabilityState("view:insights", "disabled", "enabled")).toBe("disabled");
    expect(mergeCapabilityState("view:insights", "enabled", "enabled")).toBe("enabled");
  });

  it("enforces pinning, UI-only clamping, and background-worker clamping", () => {
    for (const pinnedId of PINNED_CAPABILITY_IDS) {
      expect(clampCapabilityState(pinnedId, "hidden")).toBe("enabled");
      expect(clampCapabilityState(pinnedId, "disabled")).toBe("enabled");
    }
    expect(clampCapabilityState("hide:terminal", "disabled")).toBe("hidden");
    expect(clampCapabilityState("hide:manvi", "disabled")).toBe("hidden");
    expect(clampCapabilityState("hide:host-load", "disabled")).toBe("hidden");
    expect(clampCapabilityState("widget:language", "disabled")).toBe("hidden");
    expect(clampCapabilityState("bg:ci-watch", "hidden")).toBe("enabled");
    expect(clampCapabilityState("bg:ci-watch", "disabled")).toBe("disabled");
    // Unknown IDs round-trip untouched.
    expect(clampCapabilityState("surface:future-plane", "disabled")).toBe("disabled");
  });

  it("maps legacy interfaceStore hidden lists into capability states and merges with tools.json v1", () => {
    const fromPrefs = capabilitiesFromInterfacePrefs({
      hiddenViews: ["insights", "work"],
      hiddenSections: ["work:remote", "work:overview"],
      hiddenSurfaces: ["fleet"],
      showLanguageBar: false,
      showHarnessBadges: false,
      statusBarWidgets: {
        language: true,
        cadence: false,
        host_load: false,
        manvi: true,
        palette: false,
        shortcuts: true,
      },
    });
    expect(fromPrefs).toEqual({
      "view:insights": "hidden",
      "section:work:remote": "hidden",
      "surface:fleet": "hidden",
      "widget:language": "hidden",
      "widget:cadence": "hidden",
      "widget:palette": "hidden",
      "hide:manvi": "hidden",
      "hide:host-load": "hidden",
    });

    const fromV1 = capabilitiesFromLegacyDisabled([
      "view:insights",
      "hide:terminal",
      "bg:ci-watch",
      "view:work",
    ]);
    const merged = mergeCapabilityMaps(fromPrefs, fromV1);
    // disabled wins over hidden for view:insights
    expect(merged["view:insights"]).toBe("disabled");
    // hide:terminal clamps to hidden
    expect(merged["hide:terminal"]).toBe("hidden");
    // bg:ci-watch stays disabled
    expect(merged["bg:ci-watch"]).toBe("disabled");
    // view:work is pinned and omitted
    expect(merged["view:work"]).toBeUndefined();
    expect(legacyDisabledFromCapabilities(merged)).toEqual([
      "bg:ci-watch",
      "hide:host-load",
      "hide:manvi",
      "hide:terminal",
      "view:insights",
    ]);
  });
});

describe("capabilityStore selectors", () => {
  it("resolves isEnabled, isVisible, and visibilityReason cleanly across states", () => {
    const state = {
      states: {
        "view:history": "hidden" as const,
        "view:insights": "disabled" as const,
        "section:work:remote": "hidden" as const,
        "section:code:map": "disabled" as const,
        "surface:fleet": "hidden" as const,
        "widget:language": "hidden" as const,
      },
      unreadable: false,
    };

    expect(capabilityStateOf(state, "view:work")).toBe("enabled");
    expect(isCapabilityEnabled(state, "view:history")).toBe(true);
    expect(isCapabilityVisible(state, "view:history")).toBe(false);
    expect(isCapabilityVisible(state, "view:history", { active: true })).toBe(true);
    expect(capabilityVisibilityReason(state, "view:history")).toBe(CAPABILITY_HIDDEN_REASON);

    expect(isCapabilityEnabled(state, "view:insights")).toBe(false);
    expect(isCapabilityVisible(state, "view:insights", { active: true })).toBe(false);
    expect(capabilityVisibilityReason(state, "view:insights")).toBe(CAPABILITY_DISABLED_REASON);

    // Child section of a disabled view is also disabled.
    expect(isCapabilityEnabled(state, "section:insights:health")).toBe(false);
    expect(capabilityVisibilityReason(state, "section:insights:health")).toBe(
      CAPABILITY_DISABLED_REASON,
    );

    // Hidden status-bar widget is enabled (sampling continues) but not visible.
    expect(isCapabilityEnabled(state, "widget:language")).toBe(true);
    expect(isCapabilityVisible(state, "widget:language")).toBe(false);

    // Unreadable fails open.
    const unreadable = { ...state, unreadable: true };
    expect(isCapabilityVisible(unreadable, "view:insights")).toBe(true);
    expect(capabilityVisibilityReason(unreadable, "view:insights")).toBeUndefined();
  });

  it("filters view navigation and sections exclusively through capabilityStore", () => {
    const state = {
      states: {
        "view:history": "hidden" as const,
        "view:insights": "disabled" as const,
        "section:work:remote": "disabled" as const,
      },
      unreadable: false,
    };
    const navDefault = visibleViewNavForCapabilities(state, { activeTab: "work" }).map(
      (item) => item.id,
    );
    expect(navDefault).not.toContain("history");
    expect(navDefault).not.toContain("insights");

    // Active hidden view reappears in the bar; disabled view never does.
    const navWithHiddenActive = visibleViewNavForCapabilities(state, {
      activeTab: "history",
    }).map((item) => item.id);
    expect(navWithHiddenActive).toContain("history");
    expect(navWithHiddenActive).not.toContain("insights");

    const sections = visibleSectionsForCapabilities(state, "work").map((s) => s.id);
    expect(sections).toContain("overview");
    expect(sections).not.toContain("remote");
  });
});

describe("createCapabilityStore runtime & persistence", () => {
  it("hydrates synchronously from localStorage cache, migrates legacy prefs once, and preserves unknown IDs", async () => {
    const storage = memoryStorage({
      [CAPABILITIES_CACHE_KEY]: JSON.stringify({ "widget:cadence": "hidden" }),
    });
    let savedPayload: Record<string, string> | null = null;
    const invoke = vi.fn(async <T>(cmd: string, args?: Record<string, unknown>): Promise<T> => {
      if (cmd === "cmd_capabilities") {
        const view: CapabilitiesView = {
          states: {
            "view:insights": "disabled",
            "surface:future-plane": "disabled",
          },
          disabled: ["surface:future-plane", "view:insights"],
          unreadable: false,
          error: null,
          knownBackground: ["bg:ci-watch", "bg:devmap-live-refresh"],
        };
        return view as T;
      }
      if (cmd === "cmd_capabilities_save") {
        savedPayload = (args?.states as Record<string, string>) ?? {};
        const view: CapabilitiesView = {
          states: { ...savedPayload } as Record<string, "enabled" | "hidden" | "disabled">,
          disabled: Object.entries(savedPayload)
            .filter(([, s]) => s === "disabled")
            .map(([id]) => id),
          unreadable: false,
          error: null,
          knownBackground: ["bg:ci-watch", "bg:devmap-live-refresh"],
        };
        return view as T;
      }
      throw new Error(`unexpected cmd ${cmd}`);
    });

    const store = createCapabilityStore({
      invoke,
      storage,
      readLegacyPrefs: () => ({
        hiddenViews: ["history"],
        hiddenSections: [],
        hiddenSurfaces: [],
        showLanguageBar: true,
        showHarnessBadges: true,
        statusBarWidgets: {
          language: true,
          cadence: true,
          host_load: true,
          manvi: true,
          palette: true,
          shortcuts: true,
        },
      }),
    });

    // Synchronous cache hydration before Rust answers.
    expect(store.isVisible("widget:cadence")).toBe(false);

    await store.load();
    // Legacy hiddenViews ("history") merged with Rust view:insights ("disabled") and unknown preserved.
    expect(store.stateOf("view:history")).toBe("hidden");
    expect(store.stateOf("view:insights")).toBe("disabled");
    expect(get(store).unknown).toEqual({ "surface:future-plane": "disabled" });
    expect(savedPayload).toEqual({
      "view:history": "hidden",
      "view:insights": "disabled",
      "surface:future-plane": "disabled",
    });

    // Updating a capability preserves the unknown id verbatim.
    await store.setState("hide:manvi", "disabled");
    expect(store.stateOf("hide:manvi")).toBe("hidden");
    expect(savedPayload).toEqual({
      "hide:manvi": "hidden",
      "view:history": "hidden",
      "view:insights": "disabled",
      "surface:future-plane": "disabled",
    });

    // Cache reflects known states.
    expect(JSON.parse(storage.dump()[CAPABILITIES_CACHE_KEY])).toEqual({
      "hide:manvi": "hidden",
      "view:history": "hidden",
      "view:insights": "disabled",
    });
  });

  it("ensures every registry entry has valid allowedStates and unique ID", () => {
    expect(CAPABILITY_REGISTRY.length).toBeGreaterThan(15);
    expect(CAPABILITY_BY_ID.size).toBe(CAPABILITY_REGISTRY.length);
    for (const cap of CAPABILITY_REGISTRY) {
      expect(cap.allowedStates.length).toBeGreaterThan(0);
      expect(cap.allowedStates).toContain("enabled");
      if (cap.pinned) {
        expect(cap.allowedStates).toEqual(["enabled"]);
      }
    }
  });
});
