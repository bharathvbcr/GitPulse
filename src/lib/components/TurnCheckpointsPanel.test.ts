import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";
import { resetHostPlatformForTests } from "../stores/platformStore";

afterEach(() => resetHostPlatformForTests());

describe("TurnCheckpointsPanel capability notice", () => {
  it("shows a clear notice when hostPlatform.turn_checkpoints is false", () => {
    resetHostPlatformForTests({
      os: "linux",
      dock_hiding: false,
      browser_sessions: false,
      native_material: false,
      liquid_glass: false,
      high_refresh: false,
      turn_checkpoints: false,
      secret_store: true,
      persistent_terminals: true,
    });
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain('data-testid="turn-checkpoints-unsupported"');
    expect(body).toContain("Automatic turn checkpoint capture is not enabled on this host.");
  });

  it("omits the unsupported notice when hostPlatform.turn_checkpoints is true", () => {
    resetHostPlatformForTests({
      os: "windows",
      dock_hiding: false,
      browser_sessions: false,
      native_material: false,
      liquid_glass: false,
      high_refresh: false,
      turn_checkpoints: true,
      secret_store: true,
      persistent_terminals: true,
    });
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).not.toContain('data-testid="turn-checkpoints-unsupported"');
  });
});
