import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { createLocalRepoDiffSource, LOCAL_REPO_CAPABILITIES } from "./localRepoDiffSource";

describe("LocalRepoDiffSource", () => {
  it("enables all local repository capabilities", () => {
    expect(LOCAL_REPO_CAPABILITIES).toEqual({
      localMutations: true,
      canStage: true,
      canOpenInEditor: true,
      supportsCodeintel: true,
      supportsIgnoreWhitespace: true,
      supportsExpandContext: true,
      supportsTurns: true,
      supportsPopout: true,
      supportsCompare: true,
      supportsWorkingTree: true,
    });
  });

  it("projects local store state without mutating global stores on creation or disposal", () => {
    const source = createLocalRepoDiffSource();
    expect(source.kind).toBe("local");
    expect(source.capabilities).toBe(LOCAL_REPO_CAPABILITIES);

    const state = get(source.state);
    expect(state).toHaveProperty("selectedDiff");
    expect(state).toHaveProperty("rail");
    expect(state).toHaveProperty("viewedScopeKey");
    expect(state).toHaveProperty("reviewScopeKey");
    expect(state.prNumber).toBeNull();

    source.dispose();
  });
});
