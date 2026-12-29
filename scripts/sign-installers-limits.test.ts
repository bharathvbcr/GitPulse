// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// How long sign-installers.yml waits for Apple, and how long it keeps what it signed.
// The notarize() function is taken out of the workflow and run with a stand-in xcrun.

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";

const read = (name: string) => readFileSync(new URL(`../.github/workflows/${name}`, import.meta.url), "utf8");
const at = (node: unknown, ...keys: string[]): unknown => keys.reduce((here, key) => (here instanceof Map ? here.get(key) : undefined), node);
const text = (node: unknown) => (node as { value?: string } | undefined)?.value?.trim();

const sign = parseWorkflowYaml(read("sign-installers.yml"));
const jobs = at(sign, "jobs") as Map<string, unknown>;

function notarize(): { limit: number; body: string } {
  const run = (at(jobs, "sign-macos", "steps") as unknown[])
    .map((step) => (at(step, "run") as { value?: string } | undefined)?.value ?? "")
    .find((script) => script.includes("notarize() {"))!;
  const lines = run.split("\n");
  const start = lines.findIndex((line) => line.startsWith("NOTARY_WAIT="));
  const end = lines.findIndex((line, index) => index > start && line === "}");
  expect(start, "no NOTARY_WAIT limit before notarize()").toBeGreaterThanOrEqual(0);
  expect(end).toBeGreaterThan(start);
  const limit = /^NOTARY_WAIT=(\d+)m$/.exec(lines[start]);
  return { limit: Number(limit?.[1]), body: lines.slice(start, end + 1).join("\n") };
}

it("gives the job room for every notarization to use its whole limit", () => {
  const run = (at(jobs, "sign-macos", "steps") as unknown[]).map((step) => (at(step, "run") as { value?: string } | undefined)?.value ?? "").join("\n");
  const waits = run.match(/^\s*notarize "/gm)!.length;
  expect(waits).toBe(3);
  const job = Number(text(at(jobs, "sign-macos", "timeout-minutes")));
  expect(job).toBe(120);
  // Half an hour is left for signing, stapling and the uploads.
  expect(waits * notarize().limit).toBeLessThanOrEqual(job - 30);
});

describe.runIf(process.platform !== "win32")("notarize()", () => {
  const accepted = '{"id":"stand-in","status":"Accepted"}';
  const run = (mode: "api" | "apple-id", output: string, exit: number) => {
    const { body } = notarize();
    const script = `set -euo pipefail
xcrun() { printf 'ARGS %s\\n' "$*" >&2; printf '%s' "$FAKE_OUTPUT"; return "$FAKE_EXIT"; }
${body}
notarize /work/dir/Waylode.dmg
echo PASSED`;
    return spawnSync("bash", ["--noprofile", "--norc", "-eo", "pipefail", "-c", script], {
      encoding: "utf8",
      timeout: 30_000,
      env: {
        ...process.env, NOTARY_MODE: mode, API_KEY_PATH: "k", APPLE_API_KEY_ID: "i", APPLE_API_ISSUER: "s",
        APPLE_ID: "a", APPLE_PASSWORD: "p", APPLE_TEAM_ID: "t", FAKE_OUTPUT: output, FAKE_EXIT: String(exit),
      },
    });
  };

  it.each(["api", "apple-id"] as const)("bounds the %s wait and passes an accepted file", (mode) => {
    const result = run(mode, accepted, 0);
    expect(result.status, result.stdout + result.stderr).toBe(0);
    expect(result.stderr).toContain(`--wait --timeout ${notarize().limit}m --output-format json`);
    expect(result.stdout).toContain("PASSED");
  });

  it.each([
    ["rejected, with exit 0", '{"id":"x","status":"Invalid"}', 0, /::error::Apple did not accept Waylode\.dmg .*status Invalid/],
    ["still in progress when the limit ran out", '{"id":"x","status":"In Progress"}', 0, /::error::No notarization verdict for Waylode\.dmg .*In Progress.*30m wait ran out/],
    ["nothing readable", "", 1, /::error::No notarization verdict for Waylode\.dmg .*unknown.*exit 1/],
    ["not JSON", "Error: timed out", 1, /::error::No notarization verdict/],
    ["accepted by a command that failed", accepted, 1, /::error::No notarization verdict .*exit 1/],
  ])("fails and says why: %s", (_what, output, exit, message) => {
    const result = run("api", output, exit);
    expect(result.status).not.toBe(0);
    expect(result.stdout).toMatch(message);
    expect(result.stdout).not.toContain("PASSED");
  });
});

it("keeps the signed artifacts as long as the caller asks, a week for a release", () => {
  const input = at(sign, "on", "workflow_call", "inputs", "retention-days");
  expect(text(at(input, "type"))).toBe("number");
  expect(text(at(input, "default"))).toBe("1");
  const uploads = [...jobs.values()]
    .flatMap((job) => at(job, "steps") as unknown[])
    .filter((step) => text(at(step, "uses"))?.startsWith("actions/upload-artifact@"));
  expect(uploads).toHaveLength(4);
  for (const step of uploads) expect(text(at(step, "with", "retention-days"))).toBe("${{ inputs.retention-days }}");
  expect(text(at(parseWorkflowYaml(read("release.yml")), "jobs", "sign", "with", "retention-days"))).toBe("7");
  expect(at(parseWorkflowYaml(read("nightly.yml")), "jobs", "sign", "with", "retention-days")).toBeUndefined();
});
