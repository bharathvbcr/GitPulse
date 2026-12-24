import { describe, expect, it, beforeEach } from "vitest";
import { get } from "svelte/store";
import type { Component } from "svelte";
import { extensionSlotRegistry, isShellExtensionSlotId } from "./extensionSlots";

// eslint-disable-next-line @typescript-eslint/no-explicit-any
const dummyLoader = () => Promise.resolve({ default: (() => {}) as unknown as Component<any> });

describe("extensionSlotRegistry", () => {
  beforeEach(() => {
    extensionSlotRegistry.clear();
  });

  it("validates known shell slot ids", () => {
    expect(isShellExtensionSlotId("app:titlebar-right")).toBe(true);
    expect(isShellExtensionSlotId("app:global-overlays")).toBe(true);
    expect(isShellExtensionSlotId("settings:section-content")).toBe(true);
    expect(isShellExtensionSlotId("settings:section-footer")).toBe(true);
    expect(isShellExtensionSlotId("statusbar:left-overlay")).toBe(true);
    expect(isShellExtensionSlotId("statusbar:right-overlay")).toBe(true);
    expect(isShellExtensionSlotId("terminal:header-actions")).toBe(true);
    expect(isShellExtensionSlotId("terminal:overlays")).toBe(true);
    expect(isShellExtensionSlotId("unknown:slot")).toBe(false);
  });

  it("registers, sorts by priority, deduplicates by id, and unregisters cleanly", () => {
    const disposeB = extensionSlotRegistry.register({
      id: "overlay-b",
      slot: "statusbar:right-overlay",
      priority: 20,
      load: dummyLoader,
    });
    extensionSlotRegistry.register({
      id: "overlay-a",
      slot: "statusbar:right-overlay",
      priority: 10,
      load: dummyLoader,
    });
    extensionSlotRegistry.register({
      id: "overlay-other",
      slot: "app:global-overlays",
      priority: 5,
      load: dummyLoader,
    });

    const rightEntries = extensionSlotRegistry.entriesForSlot("statusbar:right-overlay");
    expect(get(rightEntries).map((e) => e.id)).toEqual(["overlay-a", "overlay-b"]);

    // Re-registering the same id replaces the prior entry without duplicating.
    extensionSlotRegistry.register({
      id: "overlay-b",
      slot: "statusbar:right-overlay",
      priority: 1,
      load: dummyLoader,
    });
    expect(get(rightEntries).map((e) => e.id)).toEqual(["overlay-b", "overlay-a"]);

    disposeB();
    expect(get(rightEntries).map((e) => e.id)).toEqual(["overlay-a"]);

    extensionSlotRegistry.unregister("overlay-a");
    expect(get(rightEntries)).toEqual([]);
  });

  it("registers and orders extra settings sections", () => {
    const dispose = extensionSlotRegistry.registerSettingsSection({
      id: "ext-second",
      label: "Second",
      summary: "Second extension section",
      priority: 20,
      load: dummyLoader,
    });
    extensionSlotRegistry.registerSettingsSection({
      id: "ext-first",
      label: "First",
      summary: "First extension section",
      priority: 5,
      load: dummyLoader,
    });

    expect(get(extensionSlotRegistry.settingsSections).map((s) => s.id)).toEqual([
      "ext-first",
      "ext-second",
    ]);

    dispose();
    expect(get(extensionSlotRegistry.settingsSections).map((s) => s.id)).toEqual(["ext-first"]);
  });
});

describe("extensionSlotRegistry refusals", () => {
  beforeEach(() => extensionSlotRegistry.clear());

  it("ignores a registration with no id, an unknown slot or no label, and its disposer changes nothing", () => {
    extensionSlotRegistry.registerSettingsSection({ id: "kept", label: "Kept", summary: "", load: async () => ({}) as never });
    const disposers = [
      extensionSlotRegistry.register({ id: "", slot: "statusbar.left" } as never),
      extensionSlotRegistry.register({ id: "x", slot: "nowhere" } as never),
      extensionSlotRegistry.registerSettingsSection({ id: "kept", label: "" } as never),
      extensionSlotRegistry.registerSettingsSection({ id: "", label: "No id" } as never),
    ];
    expect(get(extensionSlotRegistry.slots)).toEqual([]);
    for (const dispose of disposers) dispose();
    expect(get(extensionSlotRegistry.settingsSections).map((s) => s.id)).toEqual(["kept"]);
    extensionSlotRegistry.unregister("kept");
    expect(get(extensionSlotRegistry.settingsSections)).toEqual([]);
  });
});
