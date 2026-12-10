import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import ModsSettingsSection from "./ModsSettingsSection.svelte";
import { modStore } from "../../mods/modStore";
import type { ModsState } from "../../mods/types";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "ModsSettingsSection.svelte"),
  "utf8",
);

afterEach(() => {
  vi.restoreAllMocks();
});

describe("ModsSettingsSection", () => {
  it("includes sidebar slots in the consent heading, keys duplicate slot IDs safely, and flags invalid entries", () => {
    const state: ModsState = {
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "community.mod",
            name: "Community Mod",
            version: "1.0.0",
            description: "Adds a sidebar button",
            author: "tester",
            tier: 1,
            requires_features: [],
            palette_commands: [],
            slots: [
              {
                id: "dup",
                slot: "sidebar:footer",
                node: { kind: "button", label: "Fetch", action_id: "repo.fetch" },
              },
              {
                id: "dup",
                slot: "sidebar:footer",
                node: { kind: "button", label: "Broken" },
              },
              {
                id: "bad-target",
                slot: "sidebar:header",
                node: { kind: "text", text: "Nope" },
              },
            ],
          },
          enabled: false,
          active: false,
          contentSha256: "deadbeef",
          needsConsent: true,
          consentReason: "New mod",
          sanitizedCss: null,
          cssWarnings: [],
          blockedByFeatures: [],
          error: null,
          installDir: "/mods/community.mod",
        },
      ],
    };

    vi.spyOn(modStore, "subscribe").mockImplementation((run) => {
      run(state);
      return () => {};
    });

    const { body } = render(ModsSettingsSection);
    expect(body).toContain("Status-bar, title-bar, and sidebar slots");
    expect(body).toContain('button "Fetch" runs repo.fetch');
    expect(body).toContain("invalid button (skipped)");
    expect(body).toContain('invalid slot "sidebar:header" (skipped)');
    expect(source).toContain("keyedList(mod.manifest.slots");
  });
});
