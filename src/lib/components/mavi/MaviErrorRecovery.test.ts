import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const maviDir = dirname(fileURLToPath(import.meta.url));
const settingsDir = join(maviDir, "..", "settings");

const MAVI_COMPONENTS = [
  "MaviAgentsTable.svelte",
  "MaviApproval.svelte",
  "MaviChanges.svelte",
  "MaviChildTabs.svelte",
  "MaviComposer.svelte",
  "MaviModePicker.svelte",
  "MaviNewThread.svelte",
  "MaviPane.svelte",
  "MaviQuestion.svelte",
  "MaviView.svelte",
] as const;

const SETTINGS_COMPONENTS = [
  "ModsSettingsSection.svelte",
  "ProfilesSettingsSection.svelte",
] as const;

const RAW_ERROR_PATTERN = /\b\w+\s+instanceof\s+Error\s*\?\s*\w+\.message\s*:\s*String\(/;

function readMavi(file: string): string {
  return readFileSync(join(maviDir, file), "utf8");
}

function readSettings(file: string): string {
  return readFileSync(join(settingsDir, file), "utf8");
}

describe("formatError migration across Mavi and Settings components", () => {
  it.each(MAVI_COMPONENTS)("routes all caught errors in %s through formatError", (file) => {
    const source = readMavi(file);
    expect(source).toContain('import { formatError } from "../../ui/formatError";');
    expect(source).toContain("formatError(");
    expect(source).not.toMatch(RAW_ERROR_PATTERN);
  });

  it.each(SETTINGS_COMPONENTS)("routes all caught errors in %s through formatError", (file) => {
    const source = readSettings(file);
    expect(source).toContain('import { formatError } from "../../ui/formatError";');
    expect(source).toContain("formatError(");
    expect(source).not.toMatch(RAW_ERROR_PATTERN);
  });
});

describe("Inline error recovery controls and alert semantics", () => {
  it("exposes an inline retry control for MaviView host initialization errors", () => {
    const source = readMavi("MaviView.svelte");
    expect(source).toContain("async function initHost()");
    expect(source).toContain("initError = null;");
    expect(source).toContain("await maviStore.init();");
    expect(source).toContain("initError = formatError(e);");

    const banner = source.slice(
      source.indexOf("{#if initError}"),
      source.indexOf('data-testid="mavi-pane-row"'),
    );
    expect(banner).toContain('role="alert"');
    expect(banner).toContain('data-testid="mavi-init-retry"');
    expect(banner).toContain("onclick={() => void initHost()}");
  });

  it("exposes retryPatch and an inline retry control for failed MaviChanges diffs", () => {
    const source = readMavi("MaviChanges.svelte");
    expect(source).toContain("function retryPatch(change: FileChange)");
    expect(source).toContain("delete fetched[key];");
    expect(source).toContain("void loadPatch(change);");

    const diffError = source.slice(
      source.indexOf('{:else if "error" in patch}'),
      source.indexOf("{:else if patch.binary}"),
    );
    expect(diffError).toContain('role="alert"');
    expect(diffError).toContain('data-testid="mavi-change-diff-retry"');
    expect(diffError).toContain("onclick={() => retryPatch(change)}");
  });

  it("catches modStore.uninstall failures with formatError and marks errorMsg as an alert", () => {
    const source = readSettings("ModsSettingsSection.svelte");
    const uninstallFn = source.slice(
      source.indexOf("async function uninstallMod("),
      source.indexOf("</script>"),
    );
    expect(uninstallFn).toContain("await modStore.uninstall(id);");
    expect(uninstallFn).toContain("errorMsg = formatError(e);");
    expect(source).toContain("onclick={() => void uninstallMod(mod.manifest.id)}");
    expect(source).toContain('<div class="text-micro text-danger" role="alert">{errorMsg}</div>');
  });

  it("marks ProfilesSettingsSection errorMsg with role='alert'", () => {
    const source = readSettings("ProfilesSettingsSection.svelte");
    expect(source).toContain('<div class="text-micro text-danger" role="alert">{errorMsg}</div>');
  });
});
