import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import { render } from "svelte/server";
import type { InstalledModView, ModsState } from "../../mods/types";

const mockModStore = vi.hoisted(() => {
  const initial: ModsState = {
    sequence: 0,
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

const here = dirname(fileURLToPath(import.meta.url));
const modsSource = readFileSync(join(here, "ModsSettingsSection.svelte"), "utf8");
const profilesSource = readFileSync(join(here, "ProfilesSettingsSection.svelte"), "utf8");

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

beforeEach(() => {
  mockModStore.store?.set({
    sequence: 0,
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
      sequence: 0,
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
      sequence: 0,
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
      sequence: 0,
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

  it("confirms destructive uninstalls, guards async actions with busy/finally, formats errors, and uses accessible alerts", () => {
    expect(modsSource).toContain("askConfirm(");
    expect(modsSource).toContain("destructive: true");
    expect(modsSource).toContain("async function uninstallMod(");
    expect(modsSource).toContain("async function disableMod(");
    expect(modsSource).toContain('formatError(e, "settings:mods")');
    expect(modsSource).not.toContain("e instanceof Error ? e.message : String(e)");
    expect(modsSource).toContain('role="alert"');
    expect(modsSource).toContain('role="status"');
    expect(modsSource).toMatch(/finally\s*\{\s*busy = false;/);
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

  it("guards async handlers with busy/finally, disables buttons while busy, formats errors, and uses accessible alerts", () => {
    expect(profilesSource).toContain("let busy = $state(false);");
    expect(profilesSource).toContain('formatError(e, "settings:profiles")');
    expect(profilesSource).not.toContain("e instanceof Error ? e.message : String(e)");
    expect(profilesSource).toContain("disabled={busy}");
    expect(profilesSource).toContain("disabled={busy || !importJson.trim()}");
    // Errors render through ErrorNotice, which carries role="alert".
    expect(profilesSource).toMatch(/role="alert"|<ErrorNotice /);
    expect(profilesSource).toContain('role="status"');
    const finallyCount = (profilesSource.match(/finally\s*\{\s*busy = false;\s*\}/g) ?? []).length;
    expect(finallyCount).toBe(4);
  });
});
