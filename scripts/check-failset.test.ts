import { spawnSync, type SpawnSyncReturns } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { wallClockBudget } from "../src/lib/testing/wallClock";
import {
  FAILSET_DIR,
  TEST_TIMEOUT_MS,
  VET_TIMEOUT_MS,
  runFailsetCheck,
  spawnBounded,
} from "./check-failset.mjs";

function makeResult(overrides: Partial<SpawnSyncReturns<string>> = {}): SpawnSyncReturns<string> {
  return {
    pid: 1,
    output: [null, "", ""],
    stdout: "",
    stderr: "",
    status: 0,
    signal: null,
    ...overrides,
  };
}

describe("check:failset child processes", () => {
  it("kills a child that outlives its deadline and reports ETIMEDOUT", () => {
    const started = Date.now();
    const result = spawnBounded("node", ["-e", "setTimeout(() => {}, 60000)"], { stdio: "ignore" }, 300);
    expect((result.error as NodeJS.ErrnoException | undefined)?.code).toBe("ETIMEDOUT");
    expect(Date.now() - started).toBeLessThan(wallClockBudget(10_000));
  });

  it("passes a child that finishes in time through unchanged", () => {
    const result = spawnBounded("node", ["-e", "process.stdout.write('ok')"], { encoding: "utf8" }, 30_000);
    expect(result.error).toBeUndefined();
    expect(result.status).toBe(0);
    expect(String(result.stdout)).toBe("ok");
  });

  it("bounds both go commands with a finite positive deadline", () => {
    for (const ms of [VET_TIMEOUT_MS, TEST_TIMEOUT_MS]) {
      expect(Number.isFinite(ms)).toBe(true);
      expect(ms).toBeGreaterThan(0);
    }
  });
});

describe("runFailsetCheck exit codes", () => {
  it("returns 0 when both go vet and go test pass", () => {
    const calls: Array<{ program: string; args: string[]; cwd: unknown; timeoutMs: number }> = [];
    const runner = vi.fn((program, args, options, timeoutMs) => {
      calls.push({ program, args, cwd: options.cwd, timeoutMs });
      return makeResult({ status: 0 });
    });

    const code = runFailsetCheck({ runner, stdio: "ignore" });
    expect(code).toBe(0);
    expect(calls).toEqual([
      { program: "go", args: ["vet", "./..."], cwd: FAILSET_DIR, timeoutMs: VET_TIMEOUT_MS },
      { program: "go", args: ["test", "-count=1", "./..."], cwd: FAILSET_DIR, timeoutMs: TEST_TIMEOUT_MS },
    ]);
  });

  it("returns 1 and still runs go test when go vet fails", () => {
    const calls: string[][] = [];
    const runner = vi.fn((_program, args) => {
      calls.push(args);
      return makeResult({ status: args[0] === "vet" ? 1 : 0 });
    });

    const code = runFailsetCheck({ runner, stdio: "ignore" });
    expect(code).toBe(1);
    expect(calls).toEqual([
      ["vet", "./..."],
      ["test", "-count=1", "./..."],
    ]);
  });

  it("returns 1 when go vet passes and go test fails", () => {
    const runner = vi.fn((_program, args) => makeResult({ status: args[0] === "test" ? 1 : 0 }));
    expect(runFailsetCheck({ runner, stdio: "ignore" })).toBe(1);
  });

  it("returns 1 when both go vet and go test fail", () => {
    const calls: string[][] = [];
    const runner = vi.fn((_program, args) => {
      calls.push(args);
      return makeResult({ status: 1 });
    });

    expect(runFailsetCheck({ runner, stdio: "ignore" })).toBe(1);
    expect(calls).toHaveLength(2);
  });

  it("returns 2 when go is missing (ENOENT)", () => {
    const stderrSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const code = runFailsetCheck({
        goBin: join(tmpdir(), "gitpulse-no-such-go-binary"),
        stdio: "ignore",
      });
      expect(code).toBe(2);
      expect(stderrSpy).toHaveBeenCalledWith(expect.stringContaining("go vet could not run"));
    } finally {
      stderrSpy.mockRestore();
    }
  });

  it("returns 2 when go vet times out", () => {
    const stderrSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const started = Date.now();
      const code = runFailsetCheck({
        goBin: process.execPath,
        stdio: "ignore",
        vetTimeoutMs: 250,
        runner: (_program, _args, options, timeoutMs) =>
          spawnBounded(process.execPath, ["-e", "setTimeout(() => {}, 60000)"], options, timeoutMs),
      });
      expect(code).toBe(2);
      expect(Date.now() - started).toBeLessThan(wallClockBudget(10_000));
      expect(stderrSpy).toHaveBeenCalledWith(expect.stringContaining("go vet could not run"));
    } finally {
      stderrSpy.mockRestore();
    }
  });

  it("returns 2 when go test times out even if go vet failed with exit 1", () => {
    const stderrSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const timeoutError = Object.assign(new Error("spawnSync go ETIMEDOUT"), { code: "ETIMEDOUT" });
      const runner = vi.fn((_program, args) => {
        if (args[0] === "vet") return makeResult({ status: 1 });
        return makeResult({ status: null, error: timeoutError });
      });

      const code = runFailsetCheck({ runner, stdio: "ignore" });
      expect(code).toBe(2);
      expect(stderrSpy).toHaveBeenCalledWith(expect.stringContaining("go test could not run"));
    } finally {
      stderrSpy.mockRestore();
    }
  });

  it("returns 2 when the failset module directory is missing", () => {
    const stderrSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const code = runFailsetCheck({
        cwd: join(tmpdir(), "gitpulse-missing-failset-dir"),
        stdio: "ignore",
      });
      expect(code).toBe(2);
      expect(stderrSpy).toHaveBeenCalledWith(expect.stringContaining("go.mod is missing"));
    } finally {
      stderrSpy.mockRestore();
    }
  });
});

describe("check:failset CLI", () => {
  it("exits 2 with an error message when go is not on PATH", () => {
    const scriptPath = fileURLToPath(new URL("./check-failset.mjs", import.meta.url));
    const result = spawnSync(process.execPath, [scriptPath], {
      encoding: "utf8",
      timeout: wallClockBudget(30_000),
      env: { ...process.env, PATH: "" },
    });
    expect(result.status).toBe(2);
    expect(result.stderr).toContain("check-failset: go vet could not run");
  });
});
