import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorkspacePresetPicker from "./WorkspacePresetPicker.svelte";
import { WORKSPACE_PRESETS } from "../../settings/profiles";
import { interfaceStore } from "../../stores/interfaceStore";
import { findBannedTerms } from "../../ui/copy/vocabulary";

const pickerSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WorkspacePresetPicker.svelte"),
  "utf8",
);

describe("WorkspacePresetPicker", () => {
  it("renders Pure Git, Full Agentic, and Minimal tiles in plain language", () => {
    const body = render(WorkspacePresetPicker).body;
    expect(body).toContain('role="radiogroup"');
    expect(body).toContain("Workspace mode");
    expect(body).toContain("Pure Git");
    expect(body).toContain("Full Agentic");
    expect(body).toContain("Minimal");
    expect(body.indexOf("Pure Git")).toBeLessThan(body.indexOf("Full Agentic"));
    expect(body.indexOf("Full Agentic")).toBeLessThan(body.indexOf("Minimal"));
  });

  it("uses roving tabindex across radio options", () => {
    interfaceStore.applySettingsPatch({ activeProfileId: null });
    const defaultBody = render(WorkspacePresetPicker).body;
    expect(defaultBody).toMatch(/data-mode="pure-git"[^>]*tabindex="0"|tabindex="0"[^>]*data-mode="pure-git"/);
    expect(defaultBody).toMatch(/data-mode="full-agentic"[^>]*tabindex="-1"|tabindex="-1"[^>]*data-mode="full-agentic"/);
    expect(defaultBody).toMatch(/data-mode="minimal"[^>]*tabindex="-1"|tabindex="-1"[^>]*data-mode="minimal"/);

    interfaceStore.applySettingsPatch({ activeProfileId: "minimal" });
    const minimalBody = render(WorkspacePresetPicker).body;
    expect(minimalBody).toMatch(/data-mode="pure-git"[^>]*tabindex="-1"|tabindex="-1"[^>]*data-mode="pure-git"/);
    expect(minimalBody).toMatch(/data-mode="minimal"[^>]*tabindex="0"|tabindex="0"[^>]*data-mode="minimal"/);
  });

  it("supports arrow-key radio navigation and waits for featureStore.load() before saving", () => {
    expect(pickerSource).toContain("ArrowRight");
    expect(pickerSource).toContain("ArrowDown");
    expect(pickerSource).toContain("ArrowLeft");
    expect(pickerSource).toContain("ArrowUp");
    expect(pickerSource).toContain("if (!$featureStore.loaded)");
    expect(pickerSource).toContain("await featureStore.load()");
  });

  it("contains zero banned UI terms or internal CLI names", () => {
    for (const preset of WORKSPACE_PRESETS) {
      expect(findBannedTerms(preset.name), preset.id).toEqual([]);
      expect(findBannedTerms(preset.summary), preset.id).toEqual([]);
      expect(preset.summary).not.toMatch(/DevCouncil|DevMap|MCP server|Manvi/i);
    }
  });
});
