import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorkspacePresetPicker from "./WorkspacePresetPicker.svelte";
import { WORKSPACE_PRESETS } from "../../settings/profiles";

describe("WorkspacePresetPicker", () => {
  it("renders an inline radiogroup with every workspace preset", () => {
    const { body } = render(WorkspacePresetPicker);
    expect(body).toContain('data-testid="workspace-preset-picker"');
    expect(body).toContain("Choose what you use");
    expect(body).toContain('role="radiogroup"');
    for (const preset of WORKSPACE_PRESETS) {
      expect(body).toContain(preset.name);
      expect(body).toContain(preset.summary);
      expect(body).toContain(`data-preset-id="${preset.id}"`);
    }
    expect(body).toContain("Optional DevCouncil &amp; Manvi tools can be installed inside Code or Agents when needed.");
  });
});
