import { describe, expect, it } from "vitest";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { readFileSync } from "node:fs";
import {
  BUILD_CARGO_ARGS,
  CARGO_ARGS,
  cargoEnv,
  executedHeadlessTests,
  headlessBinaryPaths,
  headlessTargetDir,
  judge,
  main,
} from "./check-headless-tests.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULT_TARGET = path.join(REPO_ROOT, "src-tauri", "target");

const PASSING = [
  "running 2 tests",
  "test the_version_line_lists_trust_among_the_commands ... ok",
  "test headless_build::the_refusal_names_the_command_then_lets_the_server_answer ... ok",
  "test a_kickoff_on_a_host_with_no_desktop_says_no_desktop_on_host ... ok",
  "",
  "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
].join("\n");

const EMPTY_PASS = [
  "running 1 test",
  "test the_version_line_lists_trust_among_the_commands ... ok",
  "",
  "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
].join("\n");

describe("check-headless-tests", () => {
  it("passes only when a headless-only test executed", () => {
    expect(judge({ status: 0, output: PASSING }).code).toBe(0);
    expect(executedHeadlessTests(PASSING)).toEqual([
      "headless_build::the_refusal_names_the_command_then_lets_the_server_answer",
      "a_kickoff_on_a_host_with_no_desktop_says_no_desktop_on_host",
    ]);
  });

  it("fails an exit-0 run that executed no headless test (a cfg flip leaves an empty pass)", () => {
    const verdict = judge({ status: 0, output: EMPTY_PASS });
    expect(verdict.code).toBe(1);
    expect(verdict.message).toContain("headless_build::");
  });

  it("fails when only one of the two headless-only tests ran", () => {
    const onlyTrust = PASSING.replace(/test a_kickoff[^\n]*\n/, "");
    const verdict = judge({ status: 0, output: onlyTrust });
    expect(verdict.code).toBe(1);
    expect(verdict.message).toContain("a_kickoff_on_a_host_with_no_desktop_says_no_desktop_on_host");
    const onlyKickoff = PASSING.replace(/test headless_build[^\n]*\n/, "");
    expect(judge({ status: 0, output: onlyKickoff }).code).toBe(1);
  });

  it("does not count a failed or ignored headless test as having run", () => {
    const failed = "test headless_build::x ... FAILED\ntest headless_build::y ... ignored";
    expect(executedHeadlessTests(failed)).toEqual([]);
    expect(judge({ status: 101, output: failed }).code).toBe(1);
    expect(judge({ status: null, output: PASSING }).code).toBe(1);
  });

  it("builds the headless binaries without the gui feature and tests them from the standalone headless crate, locked", () => {
    expect(BUILD_CARGO_ARGS).toContain("build");
    expect(BUILD_CARGO_ARGS).toContain("src-tauri/Cargo.toml");
    expect(BUILD_CARGO_ARGS).toContain("--no-default-features");
    // The one feature named is the one waylode-ptyd requires; never `gui`.
    expect(BUILD_CARGO_ARGS.join(" ")).toContain("--no-default-features --features ptyd");
    expect(BUILD_CARGO_ARGS).not.toContain("gui");
    expect(BUILD_CARGO_ARGS).toContain("--locked");
    for (const bin of ["waylode-hook", "waylode-mcp", "wayloded", "waylode-ptyd"]) {
      expect(BUILD_CARGO_ARGS.join(" ")).toContain(`--bin ${bin}`);
    }
    expect(CARGO_ARGS).toContain("test");
    expect(CARGO_ARGS).toContain("crates/waylode-headless-tests/Cargo.toml");
    expect(CARGO_ARGS).toContain("--locked");
    expect(CARGO_ARGS.join(" ")).toContain("--test trust_cli_process");
    expect(CARGO_ARGS.join(" ")).toContain("--test headless_wiring_process");
    expect(CARGO_ARGS.join(" ")).toContain("--test mcp_stdio");
  });

  it("builds into its own target dir, never the one a default-feature cargo test uses", () => {
    // Both builds uplift target/debug/waylode-mcp and waylode-hook; sharing one
    // dir lets a concurrent headless build replace the binary a default-feature
    // integration test is about to exec.
    const own = headlessTargetDir({});
    expect(own).not.toBe(DEFAULT_TARGET);
    expect(own).toBe(path.join(DEFAULT_TARGET, "headless"));
    expect(path.relative(DEFAULT_TARGET, own).split(path.sep)[0]).toBe("headless");
  });

  it("respects an explicit CARGO_TARGET_DIR by nesting under it, and resolves a relative one against the repo", () => {
    const explicit = path.join(path.sep, "elsewhere", "target-x");
    // resolve() is a no-op on POSIX and adds the drive on Windows, as the script does.
    expect(headlessTargetDir({ CARGO_TARGET_DIR: explicit })).toBe(path.join(path.resolve(explicit), "headless"));
    expect(headlessTargetDir({ CARGO_TARGET_DIR: "tmp/t" })).toBe(path.join(REPO_ROOT, "tmp", "t", "headless"));
    expect(headlessTargetDir({ CARGO_TARGET_DIR: "" })).toBe(path.join(DEFAULT_TARGET, "headless"));
  });

  it("spawns cargo with the headless target dir and explicit binary paths, keeping the rest of the caller's environment", () => {
    const env = cargoEnv({ PATH: "/bin", CARGO_TARGET_DIR: "/tmp/t" });
    const targetDir = path.join(path.resolve("/tmp/t"), "headless");
    expect(env.CARGO_TARGET_DIR).toBe(targetDir);
    expect(env.PATH).toBe("/bin");
    const bins = headlessBinaryPaths(targetDir);
    expect(env.WAYLODE_TEST_MCP_BIN).toBe(bins.WAYLODE_TEST_MCP_BIN);
    expect(env.WAYLODE_TEST_HOOK_BIN).toBe(bins.WAYLODE_TEST_HOOK_BIN);
    expect(env.WAYLODE_TEST_WAYLODED_BIN).toBe(bins.WAYLODE_TEST_WAYLODED_BIN);
    expect(env.WAYLODE_TEST_PTYD_BIN).toBe(bins.WAYLODE_TEST_PTYD_BIN);
    expect(headlessBinaryPaths("/t", "win32", {}).WAYLODE_TEST_MCP_BIN.endsWith("waylode-mcp.exe")).toBe(true);
    expect(
      headlessBinaryPaths("/t", "linux", { CARGO_BUILD_TARGET: "x86_64-unknown-linux-gnu" }).WAYLODE_TEST_MCP_BIN,
    ).toBe(path.join("/t", "x86_64-unknown-linux-gnu", "debug", "waylode-mcp"));
    expect(
      cargoEnv({ CARGO_TARGET_DIR: "/tmp/t", CARGO_BUILD_TARGET: "aarch64-unknown-linux-gnu" }).WAYLODE_TEST_HOOK_BIN,
    ).toBe(path.join(path.resolve("/tmp/t"), "headless", "aarch64-unknown-linux-gnu", "debug", "waylode-hook"));
    // The runner itself must use this environment, or the isolation is a function nobody calls.
    const source = readFileSync(path.join(REPO_ROOT, "scripts", "check-headless-tests.mjs"), "utf8");
    expect(source).toContain("const env = cargoEnv();");
    expect(source).toContain("runCargo(BUILD_CARGO_ARGS, env,");
    expect(source).toContain("runCargo(CARGO_ARGS, env,");
  });

  it("answers --help with 0 and refuses an unknown argument with 2", async () => {
    expect(await main(["--help"])).toBe(0);
    expect(await main(["--bogus"])).toBe(2);
  });
});
