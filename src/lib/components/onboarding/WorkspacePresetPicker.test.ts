import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorkspacePresetPicker from "./WorkspacePresetPicker.svelte";
import { WORKSPACE_PRESETS } from "../../settings/profiles";
import { findBannedTerms } from "../../ui/copy/vocabulary";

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

  it("contains zero banned UI terms or internal CLI names", () => {
    for (const preset of WORKSPACE_PRESETS) {
      expect(findBannedTerms(preset.name), preset.id).toEqual([]);
      expect(findBannedTerms(preset.summary), preset.id).toEqual([]);
      expect(preset.summary).not.toMatch(/DevCouncil|DevMap|MCP server|Manvi/i);
    }
  });
});
