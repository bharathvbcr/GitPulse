import { describe, expect, it } from "vitest";
import { CARGO_ARGS, executedHeadlessTests, judge, main } from "./check-headless-tests.mjs";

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

  it("builds the test target without the gui feature, locked", () => {
    expect(CARGO_ARGS).toContain("--no-default-features");
    expect(CARGO_ARGS).toContain("--locked");
    expect(CARGO_ARGS.join(" ")).toContain("--test trust_cli_process");
  });

  it("answers --help with 0 and refuses an unknown argument with 2", async () => {
    expect(await main(["--help"])).toBe(0);
    expect(await main(["--bogus"])).toBe(2);
  });
});
