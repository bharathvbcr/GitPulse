import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { ModsSnapshot } from "../../mods/types";

const mockedSnapshot = vi.hoisted(() => ({
  value: {
    sequence: 0,
    safeMode: false,
    safeModeReason: null,
    modsDir: "/mods",
    mods: [],
  } as ModsSnapshot,
}));

vi.mock("../../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string) => {
    if (command === "cmd_mods_list") return mockedSnapshot.value;
    throw new Error(`unexpected command: ${command}`);
  }),
}));

import { modStore } from "../../mods/modStore";
import ModsSettingsSection from "./ModsSettingsSection.svelte";

describe("ModsSettingsSection", () => {
  it("renders without throwing each_key_duplicate when given duplicate mod, command, and slot IDs", async () => {
    mockedSnapshot.value = {
      sequence: 0,
      safeMode: false,
      safeModeReason: null,
      modsDir: "/mods",
      mods: [
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "colliding-mod",
            name: "First Card",
            version: "1.0.0",
            description: "First card",
            author: "tester",
            tier: 1,
            requires_features: [],
            palette_commands: [
              { id: "dup-cmd", label: "Command A", action_id: "view.code" },
              { id: "dup-cmd", label: "Command B", action_id: "view.work" },
            ],
            slots: [
              { id: "dup-slot", slot: "status.left", node: { kind: "text", text: "One" } },
              { id: "dup-slot", slot: "status.right", node: { kind: "text", text: "Two" } },
            ],
          },
          enabled: false,
          active: false,
          contentSha256: "a".repeat(64),
          needsConsent: false,
          consentReason: null,
          sanitizedCss: null,
          cssWarnings: [],
          blockedByFeatures: [],
          error: null,
          installDir: "/mods/colliding-mod",
        },
        {
          manifest: {
            schema: "waylode-mod/1",
            id: "colliding-mod",
            name: "Second Card",
            version: "2.0.0",
            description: "Second card",
            author: "tester",
            tier: 1,
            requires_features: [],
            palette_commands: [{ id: "dup-cmd", label: "Command C", action_id: "view.history" }],
            slots: [{ id: "dup-slot", slot: "status.left", node: { kind: "text", text: "Three" } }],
          },
          enabled: false,
          active: false,
          contentSha256: "b".repeat(64),
          needsConsent: false,
          consentReason: null,
          sanitizedCss: null,
          cssWarnings: [],
          blockedByFeatures: [],
          error: "Mod manifest id mismatch",
          installDir: "/mods/colliding-mod-impostor",
        },
      ],
    };

    await modStore.refresh();
    const { body } = render(ModsSettingsSection);
    expect(body).toContain("First Card");
    expect(body).toContain("Second Card");
    expect(body).toContain("Command A");
    expect(body).toContain("Command B");
    expect(body).toContain("Command C");
  });
});
