import { describe, expect, it } from "vitest";
import {
  loadStandaloneCrates,
  main,
  normalizeOs,
  parseArgs,
  runStandaloneCrateChecks,
  selectStandaloneCrates,
  standaloneCrateCommands,
  standaloneCrateGates,
} from "./check-standalone-crates.mjs";

describe("standalone crates registry and runner", () => {
  it("loads the four standalone crates and excludes the fuzz crate", () => {
    const crates = loadStandaloneCrates();
    expect(crates.map((c) => c.name)).toEqual([
      "waylode-worktree",
      "waylode-gate-proxy",
      "waylode-vt",
      "waylode-protocol",
    ]);
    expect(crates.some((c) => c.manifest.includes("/fuzz/"))).toBe(false);
    const protocol = crates.find((c) => c.name === "waylode-protocol");
    expect(protocol).toMatchObject({
      dir: "src-tauri/crates/waylode-protocol",
      manifest: "src-tauri/crates/waylode-protocol/Cargo.toml",
      os: ["linux", "macos", "windows"],
      needsDevmap: false,
      needsTauriDeps: false,
    });
  });

  it("normalizes platform strings from Node and GitHub Actions", () => {
    expect(normalizeOs("linux")).toBe("linux");
    expect(normalizeOs("ubuntu-latest")).toBe("linux");
    expect(normalizeOs("darwin")).toBe("macos");
    expect(normalizeOs("macOS")).toBe("macos");
    expect(normalizeOs("win32")).toBe("windows");
    expect(normalizeOs("Windows")).toBe("windows");
    expect(() => normalizeOs("solaris")).toThrow(/Unsupported OS/);
  });

  it("filters crates by OS, group, and explicit crate name", () => {
    const crates = loadStandaloneCrates();
    expect(selectStandaloneCrates(crates, { os: "windows", group: "lightweight" }).map((c) => c.name)).toEqual([
      "waylode-protocol",
    ]);
    expect(selectStandaloneCrates(crates, { os: "linux", group: "lightweight" }).map((c) => c.name)).toEqual([
      "waylode-gate-proxy",
      "waylode-vt",
      "waylode-protocol",
    ]);
    expect(selectStandaloneCrates(crates, { os: "macos", group: "tauri" }).map((c) => c.name)).toEqual([
      "waylode-worktree",
    ]);
    expect(selectStandaloneCrates(crates, { os: "linux", group: "all" }).map((c) => c.name)).toEqual([
      "waylode-worktree",
      "waylode-gate-proxy",
      "waylode-vt",
      "waylode-protocol",
    ]);
    expect(() => selectStandaloneCrates(crates, { crateNames: ["nonexistent"] })).toThrow(/Unknown standalone crate/);
  });

  it("builds locked fmt, clippy, and serial test commands for every crate", () => {
    const crates = loadStandaloneCrates();
    const gates = standaloneCrateGates(crates);
    expect(gates).toHaveLength(crates.length * 3);
    for (const crate of crates) {
      const cmds = standaloneCrateCommands(crate);
      expect(cmds.map((c) => c.kind)).toEqual(["fmt", "clippy", "test"]);
      expect(cmds[0].args).toEqual(["fmt", "--manifest-path", crate.manifest, "--", "--check"]);
      expect(cmds[1].args).toEqual(["clippy", "--manifest-path", crate.manifest, "--locked", "--all-targets", "--", "-D", "warnings"]);
      expect(cmds[2].args).toEqual(["test", "--manifest-path", crate.manifest, "--locked", "--no-fail-fast", "--", "--test-threads=1"]);
    }
  });

  it("does not stop on the first failing check so all failures are reported in one run", () => {
    const crates = selectStandaloneCrates(loadStandaloneCrates(), { os: "linux", group: "lightweight" });
    const seen: string[] = [];
    const results = runStandaloneCrateChecks(crates, {
      log: () => {},
      run: (gate) => {
        seen.push(gate.id);
        return { ok: gate.id !== "gate-proxy-fmt", detail: gate.id === "gate-proxy-fmt" ? "exit 1" : "exit 0", ms: 1 };
      },
    });
    expect(seen).toHaveLength(crates.length * 3);
    expect(results.filter((r) => !r.outcome.ok).map((r) => r.gate.id)).toEqual(["gate-proxy-fmt"]);
  });

  it("handles CLI flags --help, --list, unknown flags, and pass/fail exit codes", () => {
    const out: string[] = [];
    const errs: string[] = [];
    expect(main(["--help"], { log: (l) => out.push(l), err: (l) => errs.push(l) })).toBe(0);
    expect(out.join("\n")).toContain("Usage: node scripts/check-standalone-crates.mjs");

    out.length = 0;
    expect(main(["--list"], { log: (l) => out.push(l), err: (l) => errs.push(l) })).toBe(0);
    expect(out.join("\n")).toContain("waylode-protocol (src-tauri/crates/waylode-protocol/Cargo.toml)");

    errs.length = 0;
    expect(main(["--bogus"], { log: () => {}, err: (l) => errs.push(l) })).toBe(2);
    expect(errs.join("\n")).toContain("Unknown option: --bogus");

    expect(parseArgs(["--os", "win32", "--group", "lightweight", "--check", "test"])).toEqual({
      list: false,
      os: "windows",
      group: "lightweight",
      crateNames: [],
      checks: ["test"],
    });

    const passCode = main(["--os", "windows", "--group", "lightweight"], {
      log: () => {},
      err: () => {},
      run: () => ({ ok: true, detail: "exit 0", ms: 1 }),
    });
    expect(passCode).toBe(0);

    const failCode = main(["--os", "windows", "--group", "lightweight"], {
      log: () => {},
      err: () => {},
      run: (gate) => ({ ok: gate.kind !== "clippy", detail: "exit 1", ms: 1 }),
    });
    expect(failCode).toBe(1);
  });
});
