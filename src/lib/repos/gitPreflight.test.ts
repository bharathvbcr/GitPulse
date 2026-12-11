import { describe, expect, it } from "vitest";
import {
  identityProblem,
  parseGitPreflight,
  preflightProblem,
  preflightStartupNotice,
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

  it("surfaces unchecked probes and clone-floor warnings as actionable startup notices", () => {
    const unchecked = parseGitPreflight({
      status: "unchecked",
      version: null,
      message: "Git could not be checked yet: deferred under load",
      clone_ready: false,
      clone_warning: null,
      submodule_ready: false,
      submodule_warning: null,
    });
    const uncheckedNotice = preflightStartupNotice(unchecked);
    expect(uncheckedNotice).toEqual({
      tone: "unchecked",
      message: "Git could not be checked yet: deferred under load",
      canRetry: true,
    });

    const appleGit = parseGitPreflight({
      status: "ok",
      version: "git version 2.39.3 (Apple Git-146)",
      message: null,
      clone_ready: false,
      clone_warning: "Git 2.39.3 has known security flaws when cloning. Update to Git 2.45.1 or newer.",
      submodule_ready: false,
      submodule_warning: "Update to Git 2.50.1 or newer.",
    });
    const cloneNotice = preflightStartupNotice(appleGit);
    expect(cloneNotice?.tone).toBe("warn");
    expect(cloneNotice?.message).toContain("2.45.1");

    const fullGit = parseGitPreflight({
      status: "ok",
      version: "git version 2.50.1",
      message: null,
      clone_ready: true,
      clone_warning: null,
      submodule_ready: true,
      submodule_warning: null,
    });
    expect(preflightStartupNotice(fullGit)).toBeNull();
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
