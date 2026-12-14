import { describe, expect, it } from "vitest";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { readFileSync } from "node:fs";
import { CARGO_ARGS, WORKTREE_CARGO_ARGS, cargoEnv, executedHeadlessTests, headlessTargetDir, judge, main } from "./check-headless-tests.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULT_TARGET = path.join(REPO_ROOT, "src-tauri", "target");

const PASSING = [
  "running 4 tests",
  "test the_version_line_lists_trust_among_the_commands ... ok",
  "test headless_build::the_refusal_names_the_command_then_lets_the_server_answer ... ok",
  "test a_kickoff_on_a_host_with_no_desktop_says_no_desktop_on_host ... ok",
  "test headless_waylode_cli_runs_subcommands_and_refuses_gui_launches ... ok",
  "",
  "test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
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
      "headless_waylode_cli_runs_subcommands_and_refuses_gui_launches",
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

  it("builds the test target without the gui feature, locked, and runs crates/waylode-worktree tests", () => {
    expect(CARGO_ARGS).toContain("--no-default-features");
    expect(CARGO_ARGS).toContain("--locked");
    expect(CARGO_ARGS.join(" ")).toContain("--test trust_cli_process");
    expect(WORKTREE_CARGO_ARGS).toContain("--locked");
    expect(WORKTREE_CARGO_ARGS).toContain("crates/waylode-worktree/Cargo.toml");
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

  it("spawns cargo with the headless target dir, keeping the rest of the caller's environment", () => {
    const env = cargoEnv({ PATH: "/bin", CARGO_TARGET_DIR: "/tmp/t" });
    expect(env.CARGO_TARGET_DIR).toBe(path.join(path.resolve("/tmp/t"), "headless"));
    expect(env.PATH).toBe("/bin");
    // The spawn itself must use this environment, or the isolation is a function nobody calls.
    const source = readFileSync(path.join(REPO_ROOT, "scripts", "check-headless-tests.mjs"), "utf8");
    const spawnCall = /spawn\("cargo", CARGO_ARGS, \{[\s\S]*?\}\);/.exec(source)?.[0] ?? "";
    expect(spawnCall).toMatch(/env: cargoEnv\(\)/);
  });

  it("answers --help with 0 and refuses an unknown argument with 2", async () => {
    expect(await main(["--help"])).toBe(0);
    expect(await main(["--bogus"])).toBe(2);
  });
});
