import { describe, expect, it } from "vitest";
import { diffPaneShown } from "./mutationRunner";

describe("the refetch after a mutation reads the screen through the feature clamp", () => {
  const onDiff = { history: "diff" };

  it("sees History → Diff when it is on", () => {
    expect(diffPaneShown("history", onDiff, [])).toBe(true);
  });

  it("still sees History → Diff even when legacy disabledFeatures lists view:history or section:history:diff (Tier 1 core)", () => {
    expect(diffPaneShown("history", onDiff, ["view:history"])).toBe(true);
    expect(diffPaneShown("history", onDiff, ["section:history:diff"])).toBe(true);
  });
});
