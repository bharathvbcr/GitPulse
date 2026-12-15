import { describe, expect, it } from "vitest";
import {
  ATTEMPT_BRANCH_PREFIX,
  ATTEMPT_BRANCH_PREFIXES,
  isAttemptBranch,
  squashesByDefault,
} from "./attemptBranch";

describe("attemptBranch dual-prefix contract", () => {
  it("centralizes both gitpulse/ and mavi/ attempt prefixes", () => {
    expect(ATTEMPT_BRANCH_PREFIXES).toEqual(["gitpulse/", "mavi/"]);
    expect(ATTEMPT_BRANCH_PREFIX).toBe("gitpulse/");
  });

  it("matches both gitpulse/ and mavi/ branches and rejects non-attempt branches", () => {
    expect(isAttemptBranch("gitpulse/fix-login-1234abcd")).toBe(true);
    expect(isAttemptBranch("mavi/add-guardrails")).toBe(true);
    expect(isAttemptBranch("main")).toBe(false);
    expect(isAttemptBranch("feature/mavi/test")).toBe(false);
    expect(isAttemptBranch("")).toBe(false);
    expect(isAttemptBranch(null)).toBe(false);
    expect(isAttemptBranch(undefined)).toBe(false);
  });

  it("squashes both gitpulse/ and mavi/ attempt branches by default", () => {
    expect(squashesByDefault("gitpulse/task-1")).toBe(true);
    expect(squashesByDefault("mavi/thread-1")).toBe(true);
    expect(squashesByDefault("main")).toBe(false);
    expect(squashesByDefault("release/1.0")).toBe(false);
  });
});
