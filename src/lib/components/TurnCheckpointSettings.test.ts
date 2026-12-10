import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import TurnCheckpointSettings from "./TurnCheckpointSettings.svelte";

describe("TurnCheckpointSettings", () => {
  it("renders the global default toggle and repository overrides section", () => {
    const { body } = render(TurnCheckpointSettings, {
      props: {
        active: false,
        repoPath: "/Users/dev/waylode",
      },
    });
    expect(body).toContain('data-testid="turn-checkpoint-settings"');
    expect(body).toContain("Agent turn checkpoints");
    expect(body).toContain("Capture turn checkpoints by default");
    expect(body).toContain("Repository overrides");
    expect(body).toContain("Global default: Off");
  });
});
