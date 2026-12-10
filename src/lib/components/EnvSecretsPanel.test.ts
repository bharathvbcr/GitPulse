import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "EnvSecretsPanel.svelte"), "utf8");

describe("EnvSecretsPanel security and IPC contract", () => {
  it("invokes all four env parity Tauri commands", () => {
    expect(source).toContain('invoke<EnvParityReport>("cmd_scan_env_parity"');
    expect(source).toContain('invoke<RevealedEnvValue>("cmd_reveal_env_value"');
    expect(source).toContain('invoke<EnvUpdateResult>("cmd_update_env_entry"');
    expect(source).toContain('invoke<EnvSyncResult>("cmd_sync_missing_env_keys"');
  });

  it("never caches or persists plaintext secret values", () => {
    expect(source).not.toContain("createRepoPanelCache");
    expect(source).not.toContain("localStorage");
    expect(source).not.toContain("sessionStorage");
    // Revealed state is cleared on unmount and file/worktree switches.
    expect(source).toContain("onDestroy(");
    expect(source).toContain("clearSecrets()");
  });

  it("renders values masked by default", () => {
    expect(source).toContain('data-testid="env-masked-value"');
    expect(source).toContain('data-testid="env-reveal-btn"');
  });
});
