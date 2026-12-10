import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";
import { resetTurnCheckpointSettingsStoreForTests } from "../diff/turnCheckpoints";

describe("TurnCheckpointsSetting", () => {
  afterEach(() => {
    resetTurnCheckpointSettingsStoreForTests();
  });

  it("renders unchecked by default with plain-language macOS guidance", () => {
    resetTurnCheckpointSettingsStoreForTests({ enabled: false, loaded: true });
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain('role="switch"');
    expect(body).toContain('aria-label="Turn checkpoints"');
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("Off by default (macOS only)");
  });

  it("reflects enabled state from the shared turnCheckpointSettingsStore", () => {
    resetTurnCheckpointSettingsStoreForTests({ enabled: true, loaded: true });
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain('aria-label="Turn checkpoints"');
    expect(body).toContain('aria-checked="true"');
  });
});
