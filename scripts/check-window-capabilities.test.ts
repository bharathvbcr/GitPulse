import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  DEFAULT_CAPABILITIES_DIR,
  DEFAULT_LIB_RS,
  DEFAULT_POLICY_PATH,
  DEFAULT_SRC_DIR,
  main,
  syncOrCheckCapabilities,
  validatePolicyManifest,
  validateWindowPattern,
} from "./check-window-capabilities.mjs";

function withTempCapabilities(run: (dir: string) => void): void {
  const root = mkdtempSync(path.join(tmpdir(), "waylode-caps-test-"));
  const capsDir = path.join(root, "capabilities");
  cpSync(DEFAULT_CAPABILITIES_DIR, capsDir, { recursive: true });
  try {
    run(capsDir);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

describe("check-window-capabilities", () => {
  it("passes --check on the current repository tree with zero drift", () => {
    const report = syncOrCheckCapabilities();
    expect(report.ok).toBe(true);
    expect(report.unmanagedFiles).toEqual([]);
    expect(report.results.map((r) => [r.file, r.status])).toEqual([
      ["default.json", "ok"],
      ["status-popover.json", "ok"],
      ["popout.json", "ok"],
    ]);
  });

  it("fails --check (exit 1) when a permission is removed from or added to popout.json", () => {
    withTempCapabilities((capsDir) => {
      const popoutPath = path.join(capsDir, "popout.json");
      const popout = JSON.parse(readFileSync(popoutPath, "utf8")) as { permissions: string[] };

      // Remove a permission
      const removed = popout.permissions.pop();
      expect(removed).toBeTruthy();
      writeFileSync(popoutPath, `${JSON.stringify(popout, null, 2)}\n`, "utf8");

      const origErr = console.error;
      const origLog = console.log;
      console.error = () => {};
      console.log = () => {};
      try {
        expect(
          main([
            "--check",
            "--capabilities-dir",
            capsDir,
            "--policy",
            DEFAULT_POLICY_PATH,
            "--lib",
            DEFAULT_LIB_RS,
            "--src",
            DEFAULT_SRC_DIR,
          ]),
        ).toBe(1);

        // Add an extra permission not in policy
        popout.permissions.push(removed!, "allow-cmd-phantom-drift");
        writeFileSync(popoutPath, `${JSON.stringify(popout, null, 2)}\n`, "utf8");
        expect(main(["--check", "--capabilities-dir", capsDir])).toBe(1);

        // --write restores parity and subsequent --check exits 0
        expect(main(["--write", "--capabilities-dir", capsDir])).toBe(0);
        expect(main(["--check", "--capabilities-dir", capsDir])).toBe(0);
      } finally {
        console.error = origErr;
        console.log = origLog;
      }
    });
  }, 30_000);

  it("fails --check when an unmanaged capability JSON file exists in capabilities/", () => {
    withTempCapabilities((capsDir) => {
      writeFileSync(
        path.join(capsDir, "rogue.json"),
        JSON.stringify({ identifier: "rogue", windows: ["rogue"], permissions: [] }),
        "utf8",
      );
      const report = syncOrCheckCapabilities({ capabilitiesDir: capsDir });
      expect(report.ok).toBe(false);
      expect(report.unmanagedFiles).toEqual(["rogue.json"]);
    });
  });

  it("rejects unscoped window wildcards and accepts scoped prefixes", () => {
    expect(validateWindowPattern("main")).toBeNull();
    expect(validateWindowPattern("status-popover")).toBeNull();
    expect(validateWindowPattern("waylode-popout-*")).toBeNull();

    expect(validateWindowPattern("*")).toMatch(/scoped/);
    expect(validateWindowPattern("**")).toMatch(/scoped/);
    expect(validateWindowPattern("*-popout")).toMatch(/scoped/);
    expect(validateWindowPattern("a-*")).toMatch(/scoped/);
    expect(validateWindowPattern("waylode-popout-**")).toMatch(/trailing "\*"/);
    expect(validateWindowPattern("")).toMatch(/non-empty/);

    expect(() =>
      validatePolicyManifest({
        schema: "../gen/schemas/desktop-schema.json",
        windows: [
          {
            identifier: "bad",
            file: "bad.json",
            description: "unscoped",
            windows: ["*"],
            corePermissions: [],
            plugins: {},
            appCommands: { mode: "explicit", allow: [] },
          },
        ],
      }),
    ).toThrow(/scoped/);
  });

  it("answers --help with exit 0 and rejects unknown flags with exit 2", () => {
    const logged: string[] = [];
    const origLog = console.log;
    const origErr = console.error;
    console.log = (...args: unknown[]) => void logged.push(args.join(" "));
    console.error = () => {};
    try {
      expect(main(["--help"])).toBe(0);
      expect(logged.join("\n")).toContain("Usage:");
      expect(main(["--unknown-flag"])).toBe(2);
    } finally {
      console.log = origLog;
      console.error = origErr;
    }
  });
});
