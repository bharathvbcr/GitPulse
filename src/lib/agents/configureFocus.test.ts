import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  configureFocusRequest,
  requestConfigureFocus,
  takeConfigureFocus,
} from "./configureFocus";

describe("configureFocus", () => {
  it("stores, trims repoPath, increments sequence, and consumes once", () => {
    expect(takeConfigureFocus()).toBeNull();

    requestConfigureFocus("mcp", "  /repo/demo  ");
    const peeked = get(configureFocusRequest);
    expect(peeked).toMatchObject({ tab: "mcp", repoPath: "/repo/demo" });

    const first = takeConfigureFocus();
    expect(first).toEqual(peeked);
    expect(takeConfigureFocus()).toBeNull();
    expect(get(configureFocusRequest)).toBeNull();

    requestConfigureFocus("rules", "   ");
    const second = takeConfigureFocus();
    expect(second).toMatchObject({ tab: "rules", repoPath: null });
    expect(second!.seq).toBeGreaterThan(first!.seq);
  });

  it("defaults to the defaults sub-tab when called with no arguments", () => {
    requestConfigureFocus();
    const taken = takeConfigureFocus();
    expect(taken).toMatchObject({ tab: "defaults", repoPath: null });
  });
});
