import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ManviClaudeModel from "./ManviClaudeModel.svelte";
import { resetHostPlatformForTests } from "../stores/platformStore";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "ManviClaudeModel.svelte"),
  "utf8",
);

afterEach(() => resetHostPlatformForTests());

describe("ManviClaudeModel cross-platform credential store UI", () => {
  it("renders the model selector card across macOS, Linux, and Windows host platforms", () => {
    for (const os of ["macos", "linux", "windows"] as const) {
      resetHostPlatformForTests({
        os,
        dock_hiding: os === "macos",
        browser_sessions: os === "macos",
        native_material: os === "macos",
        liquid_glass: false,
        high_refresh: false,
        turn_checkpoints: true,
        secret_store: true,
        persistent_terminals: true,
      });
      const { body } = render(ManviClaudeModel);
      expect(body).toContain("Manvi's model");
      expect(body).toContain("Local model (below)");
      expect(body).toContain("Claude API");
      expect(body).toContain("Checking for an Anthropic account");
    }
  });

  it("uses platform-specific credential store copy from claudeCredentialStoreName", () => {
    expect(source).toContain("claudeCredentialStoreName($hostPlatform.os)");
    expect(source).toContain("Claude API key saved in {storeName.phrase}.");
    expect(source).toContain("{storeName.label} is unavailable: {keyStoreError}");
  });

  it("displays degraded keyring errors without hiding ~/.anthropic-accounts status", () => {
    expect(source).toContain('data-testid="manvi-claude-account"');
    expect(source).toContain('data-testid="manvi-claude-keystore-error"');
    expect(source).toContain("!keyStoreAvailable && keyStoreError");
    expect(source).toContain("~/.anthropic-accounts");
  });
});
