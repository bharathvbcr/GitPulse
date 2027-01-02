// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { ciStateFor, newestTested, nightlyChannelVersion, parseArgs, planNightly } from "./nightly-plan.mjs";
import { ROLLING_TAG } from "./publish-channel-manifests.mjs";
import { addSignedRelease, fakeGitHub, makeKey } from "./release-fakes";
import { publishChannelManifests } from "./publish-channel-manifests.mjs";
import type { Gh } from "./publish-channel-manifests.mjs";

const head = "a".repeat(40);
const other = "b".repeat(40);
const input = { head, today: "20261202", base: "0.2.5", tags: [] as { tag: string; parent: string }[], ci: "success" as const };

describe("planNightly", () => {
  it("cuts the first nightly, naming the version from the base", () => {
    expect(planNightly(input)).toMatchObject({ skip: false, version: "0.2.6-nightly.20261202", tag: "nightly-20261202", date: "20261202" });
    expect(planNightly({ ...input, base: "0.3.0-beta.2" }).version).toBe("0.3.0-nightly.20261202");
  });

  it("skips when main is the commit the last nightly was cut from, comparing the PARENT of the tagged commit", () => {
    const tags = [{ tag: "nightly-20261201", parent: head }];
    const result = planNightly({ ...input, tags });
    expect(result.skip).toBe(true);
    expect(result.reason).toMatch(/tested since nightly-20261201/);
    // A tag whose commit itself equalled HEAD could never match: it is the bump commit, not main.
    expect(planNightly({ ...input, tags: [{ tag: "nightly-20261201", parent: other }] }).skip).toBe(false);
  });

  it("compares against the newest nightly, not the first listed", () => {
    const tags = [{ tag: "nightly-20261130", parent: head }, { tag: "nightly-20261201", parent: other }];
    expect(planNightly({ ...input, tags }).skip).toBe(false);
  });

  it("--force cuts an unchanged main, but never today's tag twice", () => {
    expect(planNightly({ ...input, tags: [{ tag: "nightly-20261201", parent: head }], force: true }).skip).toBe(false);
    const again = planNightly({ ...input, tags: [{ tag: "nightly-20261202", parent: other }], force: true });
    expect(again.skip).toBe(true);
    expect(again.reason).toMatch(/already published/);
  });

  it.each(["failure", "pending", "missing"] as const)("skips a main whose CI is %s", (ci) => {
    const result = planNightly({ ...input, ci });
    expect(result.skip).toBe(true);
    expect(result.reason).toContain(ci);
  });

  it("counts only a PUBLISHED nightly: an orphan tag from a failed run never makes main look unchanged", () => {
    // nightly-20261201 was tagged from head, then the run failed: it is in `unpublished`, not `tags`.
    const result = planNightly({ ...input, tags: [], unpublished: ["nightly-20261201"] });
    expect(result.skip).toBe(false);
    // The last PUBLISHED nightly is the comparison point, not the newer orphan.
    const older = planNightly({ ...input, tags: [{ tag: "nightly-20261130", parent: head }], unpublished: ["nightly-20261201"] });
    expect(older.skip).toBe(true);
    expect(older.reason).toMatch(/tested since nightly-20261130/);
  });

  it("fails loudly, not green, when today's tag exists with no published release", () => {
    expect(() => planNightly({ ...input, unpublished: ["nightly-20261202"] })).toThrow(/without a published release/);
    expect(planNightly({ ...input, tags: [{ tag: "nightly-20261202", parent: other }] }).reason).toMatch(/already published/);
    expect(() => planNightly({ ...input, unpublished: ["v1"] })).toThrow(/not a nightly tag/);
  });

  it("fails loudly, not green, when the planned version would not be above what nightly.json holds", () => {
    // main is still at 0.2.5, but a stable 0.2.6 was tagged off it: 0.2.6-nightly.D is below 0.2.6.
    expect(() => planNightly({ ...input, channelHead: "0.2.6" })).toThrow(/is not above 0.2.6.*bump it/);
    expect(() => planNightly({ ...input, channelHead: "0.2.6-nightly.20261202" })).toThrow(/is not above/);
    expect(() => planNightly({ ...input, channelHead: "0.2.6-nightly.20261201" })).not.toThrow();
    expect(() => planNightly({ ...input, channelHead: null })).not.toThrow();
    // A skip for another reason is still a skip: the check guards only a nightly about to be cut.
    expect(planNightly({ ...input, ci: "failure", channelHead: "0.9.9" }).skip).toBe(true);
  });

  it("reads nightly.json's version from the rolling release, null when there is none", () => {
    const g = fakeGitHub();
    expect(nightlyChannelVersion("o/r", g.gh, () => {})).toBeNull();
    const key = makeKey();
    addSignedRelease(g, key, { version: "0.2.6" });
    publishChannelManifests({ gh: g.gh, sleep: () => {}, pubkey: key.pubkey, action: "publish", tag: "v0.2.6" });
    expect(g.releases.has(ROLLING_TAG)).toBe(true);
    expect(nightlyChannelVersion("o/r", g.gh, () => {})).toBe("0.2.6");
    g.releases.get(ROLLING_TAG)!.assets.find((a) => a.name === "nightly.json")!.bytes = "{}";
    expect(() => nightlyChannelVersion("o/r", g.gh, () => {})).toThrow(/does not carry a release version/);
  });

  it("refuses bad inputs instead of guessing", () => {
    expect(() => planNightly({ ...input, head: "abc" })).toThrow(/full commit SHA/);
    expect(() => planNightly({ ...input, today: "20261340" })).toThrow(/calendar day/);
    expect(() => planNightly({ ...input, base: "0.2" })).toThrow(/not a release version/);
    expect(() => planNightly({ ...input, tags: [{ tag: "v0.2.5", parent: head }] })).toThrow(/not a nightly tag/);
  });
});

describe("ciStateFor", () => {
  const reply = (runs: unknown[]): Gh => () => ({ status: 200, body: JSON.stringify({ workflow_runs: runs }) });
  const run = (over: object) => ({ head_sha: head, event: "push", status: "completed", conclusion: "success", ...over });

  it("reads success, failure, pending and missing", () => {
    expect(ciStateFor("o/r", head, reply([run({})]))).toBe("success");
    expect(ciStateFor("o/r", head, reply([run({ conclusion: "failure" })]))).toBe("failure");
    expect(ciStateFor("o/r", head, reply([run({ status: "in_progress", conclusion: null })]))).toBe("pending");
    expect(ciStateFor("o/r", head, reply([]))).toBe("missing");
    expect(ciStateFor("o/r", head, reply([run({ head_sha: other })]))).toBe("missing");
  });

  it("fails loud, not 'red', when the API cannot be read", () => {
    const down: Gh = () => ({ status: 500, body: "" });
    expect(() => ciStateFor("o/r", head, down)).toThrow(/still failing/);
    expect(() => ciStateFor("o/r", head, () => ({ status: 200, body: "{}" }))).toThrow(/malformed/);
  });
});

describe("newestTested", () => {
  const [newest, tested, older] = ["1", "2", "3"].map((c) => c.repeat(40));
  const green = (sha: string, over = {}) => ({ head_sha: sha, head_branch: "main", event: "push", status: "completed", conclusion: "success", ...over });
  /** The list of green runs, then HEAD's own newest run. */
  const api = (runs: unknown[], own: unknown[] = []): Gh => (_method, url) => ({ status: 200, body: JSON.stringify({ workflow_runs: url.includes("head_sha=") ? own : runs }) });

  it("takes the newest commit CI finished green while HEAD's run is still waiting", () => {
    const waiting = [{ head_sha: newest, event: "push", status: "queued", conclusion: null }];
    expect(newestTested("o/r", [newest, tested, older], null, api([green(older), green(tested)], waiting))).toEqual({ head: tested, ci: "success" });
    expect(newestTested("o/r", [newest, tested], null, api([green(newest), green(tested)]))).toEqual({ head: newest, ci: "success" });
  });

  it("never goes back past the commit of the last nightly", () => {
    expect(newestTested("o/r", [newest, tested, older], tested, api([green(older)]))).toEqual({ head: newest, ci: "missing" });
    // That commit itself is found, and planNightly then says nothing is new.
    const same = newestTested("o/r", [newest, tested, older], tested, api([green(tested)]));
    expect(planNightly({ ...input, ...same, tags: [{ tag: "nightly-20261201", parent: tested }] }).skip).toBe(true);
  });

  it("counts only a green push run of main, and fails loud when the list cannot be read", () => {
    const runs = [green(newest, { event: "workflow_dispatch" }), green(newest, { head_branch: "x" }), green(newest, { conclusion: "failure" })];
    expect(newestTested("o/r", [newest], null, api(runs)).ci).toBe("missing");
    expect(() => newestTested("o/r", [newest], null, () => ({ status: 200, body: "{}" }))).toThrow(/malformed/);
  });
});

describe("arguments", () => {
  it("parses flags and refuses the unknown", () => {
    expect(parseArgs(["--force", "--date", "20261202"])).toMatchObject({ force: true, date: "20261202" });
    expect(() => parseArgs(["--date"])).toThrow(/requires a value/);
    expect(() => parseArgs(["--bogus"])).toThrow(/unknown argument/);
  });
});
