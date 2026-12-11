import { describe, expect, it } from "vitest";
import {
  identityProblem,
  parseGitPreflight,
  preflightCloneHint,
  preflightNeedsRecheck,
  preflightProblem,
  preflightUncheckedHint,
} from "./gitPreflight";

describe("git preflight", () => {
  it("reports a missing or outdated git and stays quiet when it is fine", () => {
    expect(preflightProblem(parseGitPreflight({ status: "ok", version: "git version 2.45.0", message: null }))).toBeNull();
    expect(preflightProblem(parseGitPreflight({ status: "missing", version: null, message: "Git was not found." })))
      .toBe("Git was not found.");
    expect(preflightProblem(parseGitPreflight({ status: "outdated", version: "git version 2.20.1", message: "too old" })))
      .toBe("too old");
  });

  it("does not present a probe that never ran as a problem with git", () => {
    expect(preflightProblem(parseGitPreflight({ status: "unchecked", version: null, message: "busy" }))).toBeNull();
  });

  it("exposes recheck state for unchecked probes and clone-upgrade hints below 2.45.1", () => {
    const unchecked = parseGitPreflight({ status: "unchecked", version: null, message: "Git deferred under load" });
    expect(preflightNeedsRecheck(unchecked)).toBe(true);
    expect(preflightUncheckedHint(unchecked)).toBe("Git deferred under load");
    expect(preflightCloneHint(unchecked)).toBeNull();

    const belowClone = parseGitPreflight({
      status: "ok",
      version: "git version 2.39.3 (Apple Git-146)",
      message: null,
      supports_clone: false,
      supports_submodules: false,
    });
    expect(preflightNeedsRecheck(belowClone)).toBe(false);
    expect(belowClone.supports_clone).toBe(false);
    expect(belowClone.supports_submodules).toBe(false);
    expect(preflightCloneHint(belowClone)).toContain("2.45.1");

    const modern = parseGitPreflight({
      status: "ok",
      version: "git version 2.50.1",
      message: null,
      supports_clone: true,
      supports_submodules: true,
    });
    expect(modern.supports_clone).toBe(true);
    expect(modern.supports_submodules).toBe(true);
    expect(preflightCloneHint(modern)).toBeNull();
  });

  it("refuses a malformed answer instead of reading it as fine", () => {
    expect(() => parseGitPreflight({ status: "great" })).toThrow();
    expect(() => parseGitPreflight(null)).toThrow();
  });
});

describe("commit preflight errors", () => {
  it("validates an identity the way the backend does", () => {
    expect(identityProblem("Ada", "ada@gitpulse.dev")).toBeNull();
    expect(identityProblem("  ", "ada@gitpulse.dev")).toMatch(/name/);
    expect(identityProblem("Ada <x>", "ada@gitpulse.dev")).toMatch(/< or >/);
    expect(identityProblem("Ada", "ada")).toMatch(/email/);
    expect(identityProblem("Ada", "ada @x.dev")).toMatch(/email/);
    expect(identityProblem("Ada", "@x.dev")).toMatch(/email/);
  });
});
