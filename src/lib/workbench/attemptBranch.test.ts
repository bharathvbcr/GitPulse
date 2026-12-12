import { describe, expect, it } from "vitest";
import {
  ATTEMPT_BRANCH_PREFIX,
  MAVI_BRANCH_PREFIX,
  isAttemptBranch,
  squashesByDefault,
} from "./attemptBranch";

describe("attemptBranch", () => {
  it("recognizes both gitpulse/ and mavi/ branches as attempt branches", () => {
    expect(isAttemptBranch(`${ATTEMPT_BRANCH_PREFIX}fix-1234abcd`)).toBe(true);
    expect(isAttemptBranch(`${MAVI_BRANCH_PREFIX}fix-retry-ab12`)).toBe(true);
    expect(isAttemptBranch("main")).toBe(false);
    expect(isAttemptBranch("feature/mavi")).toBe(false);
    expect(isAttemptBranch("feature/gitpulse")).toBe(false);
    expect(isAttemptBranch("")).toBe(false);
    expect(isAttemptBranch(null)).toBe(false);
    expect(isAttemptBranch(undefined)).toBe(false);
  });

  it("squashes both gitpulse/ and mavi/ branches by default", () => {
    expect(squashesByDefault("gitpulse/task-1")).toBe(true);
    expect(squashesByDefault("mavi/fix-retry-ab12")).toBe(true);
    expect(squashesByDefault("main")).toBe(false);
    expect(squashesByDefault("feat/manual-branch")).toBe(false);
    expect(squashesByDefault(null)).toBe(false);
  });
});
