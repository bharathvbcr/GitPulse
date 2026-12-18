import { describe, expect, it } from "vitest";
import { compareWithHeadState } from "./commitCompare";

describe("compareWithHeadState", () => {
  it("enables compare when HEAD is attached and differs from the clicked commit", () => {
    expect(compareWithHeadState("1111111aaaaaaa", "2222222bbbbbbb", false)).toEqual({
      disabled: false,
      reason: null,
    });
  });

  it("disables compare with a clear reason when HEAD is missing", () => {
    expect(compareWithHeadState("1111111aaaaaaa", null, false)).toEqual({
      disabled: true,
      reason: "HEAD commit is unavailable",
    });
  });

  it("disables compare with a clear reason when HEAD is detached", () => {
    expect(compareWithHeadState("1111111aaaaaaa", "2222222bbbbbbb", true)).toEqual({
      disabled: true,
      reason: "HEAD is detached",
    });
  });

  it("disables compare when the clicked commit is already HEAD", () => {
    expect(compareWithHeadState("2222222bbbbbbb", "2222222", false)).toEqual({
      disabled: true,
      reason: "This commit is already HEAD",
    });
  });
});
