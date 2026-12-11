import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const pickerSource = readFileSync(new URL("./WorkspacePresetPicker.svelte", import.meta.url), "utf8");
const appSource = readFileSync(new URL("../../../App.svelte", import.meta.url), "utf8");

describe("WorkspacePresetPicker onboarding readiness and mounting", () => {
  it("loads featureStore before saving when clicked before initial load finishes", () => {
    const chooseStart = pickerSource.indexOf("async function choose(");
    const chooseEnd = pickerSource.indexOf("</script>", chooseStart);
    expect(chooseStart).toBeGreaterThan(-1);
    expect(chooseEnd).toBeGreaterThan(chooseStart);

    const body = pickerSource.slice(chooseStart, chooseEnd);
    const loadIdx = body.indexOf("await featureStore.load()");
    const saveIdx = body.indexOf("await featureStore.save(preset.disabledFeatures)");
    const patchIdx = body.indexOf("interfaceStore.applySettingsPatch(preset.prefsPatch)");

    expect(body).toContain("if (!$featureStore.loaded)");
    expect(loadIdx).toBeGreaterThan(-1);
    expect(saveIdx).toBeGreaterThan(loadIdx);
    expect(patchIdx).toBeGreaterThan(saveIdx);

    // Ensure a failed load aborts with an inline error before save or prefsPatch runs.
    const betweenLoadAndSave = body.slice(loadIdx, saveIdx);
    expect(betweenLoadAndSave).toMatch(
      /if\s*\(!\$featureStore\.loaded\)\s*\{[^}]*error\s*=[^;]+;\s*return;\s*\}/s,
    );
    // Ensure a refused save aborts with an inline error before prefsPatch runs.
    const betweenSaveAndPatch = body.slice(saveIdx, patchIdx);
    expect(betweenSaveAndPatch).toMatch(/error\s*=[^;]+;\s*return;/s);
    expect(pickerSource).toContain('role="alert"');
  });

  it("mounts the preset picker lazily on the welcome screen and ungated post-repo card", () => {
    expect(appSource).not.toMatch(/import\s+[^;]*WorkspacePresetPicker\.svelte/);
    expect(appSource).toContain("const firstRunPending = onboardingStore.firstRunPending;");
    expect(appSource).toContain("{#if $interfaceStore.activeProfileId === null}");
    expect(appSource).toContain(
      "{#if $showFirstRunCard || ($firstRunPending && $interfaceStore.activeProfileId === null)}",
    );
    const lazyMounts = appSource.match(
      /<LazyMount load=\{loadWorkspacePresetPicker\} name="the workspace preset picker" \/>/g,
    );
    expect(lazyMounts).toHaveLength(2);
  });
});
