import { describe, expect, it } from "vitest";
import {
  branchCountsEqual,
  branchListEnvelope,
  parseBranchList,
  parseTagList,
  type BranchInfo,
} from "./types";

describe("parseTagList", () => {
  it("unwraps a complete listing", () => {
    const parsed = parseTagList({
      tags: [{ name: "v1", commit_id: "abc", message: "release" }],
      truncated: false,
    });
    expect(parsed.failed).toBe(false);
    expect(parsed.truncated).toBe(false);
    expect(parsed.tags).toEqual([
      {
        name: "v1",
        commit_id: "abc",
        message: "release",
        commits_ahead_of_base: 0,
        commits_behind_base: 0,
        compared_to: null,
      },
    ]);
  });

  it("carries the comparison against the default base", () => {
    const parsed = parseTagList({
      tags: [
        {
          name: "retired/attempt",
          commit_id: "abc",
          message: null,
          commits_ahead_of_base: 16,
          commits_behind_base: 3,
          compared_to: "main",
        },
      ],
      truncated: false,
    });
    expect(parsed.failed).toBe(false);
    expect(parsed.tags[0].commits_ahead_of_base).toBe(16);
    expect(parsed.tags[0].commits_behind_base).toBe(3);
    expect(parsed.tags[0].compared_to).toBe("main");
  });

  it("reads an absent comparison as not-compared, never as zero commits ahead", () => {
    // A payload from a build that did not measure tags. Landing this as
    // `compared_to: null` is what stops the sidebar calling every tag merged.
    const parsed = parseTagList({
      tags: [{ name: "v1", commit_id: "abc" }],
      truncated: false,
    });
    expect(parsed.failed).toBe(false);
    expect(parsed.tags[0].compared_to).toBeNull();
    expect(parsed.tags[0].commits_ahead_of_base).toBe(0);
  });

  it("fails closed when a comparison field is present but the wrong type", () => {
    const bad = (tag: Record<string, unknown>) =>
      parseTagList({ tags: [{ name: "v1", commit_id: "abc", ...tag }], truncated: false }).failed;
    expect(bad({ commits_ahead_of_base: "2" })).toBe(true);
    expect(bad({ commits_behind_base: null })).toBe(true);
    expect(bad({ compared_to: 7 })).toBe(true);
  });

  it("treats a bare array as a failed read, not an empty tag list", () => {
    // The failure this prevents: cmd_list_tags used to return Vec<TagInfo>,
    // and a cap that hid older tags looked like "this repo has exactly 400".
    const parsed = parseTagList([]);
    expect(parsed.failed).toBe(true);
    expect(parsed.tags).toEqual([]);
    expect(parsed.truncated).toBe(false);
  });

  it("fails closed when truncated is missing or the shape is wrong", () => {
    expect(parseTagList({ tags: [] }).failed).toBe(true);
    expect(parseTagList({ tags: [], truncated: "yes" }).failed).toBe(true);
    expect(parseTagList({ truncated: false }).failed).toBe(true);
    expect(parseTagList(null).failed).toBe(true);
    expect(parseTagList({ tags: [{ name: 1, commit_id: "x" }], truncated: false }).failed).toBe(true);
  });

  it("carries the truncated flag through", () => {
    const parsed = parseTagList({
      tags: [{ name: "v9", commit_id: "def" }],
      truncated: true,
    });
    expect(parsed.failed).toBe(false);
    expect(parsed.truncated).toBe(true);
    expect(parsed.tags[0].message).toBeNull();
  });
});

function sampleBranch(overrides: Partial<BranchInfo> = {}): BranchInfo {
  return {
    name: "main",
    is_current: true,
    is_remote: false,
    remote_name: null,
    tip_commit_id: "abc123",
    ahead_count: 0,
    behind_count: 0,
    is_default: true,
    is_gone: false,
    last_commit_timestamp: 1_700_000_000,
    last_author: "Alice",
    last_summary: "init",
    ...overrides,
  };
}

describe("parseBranchList", () => {
  it("unwraps a valid BranchList envelope with exact local and per-remote totals", () => {
    const payload = {
      branches: [
        sampleBranch({ name: "main", is_current: true }),
        sampleBranch({ name: "origin/feat", is_current: false, is_remote: true, remote_name: "origin" }),
      ],
      local_total: 1,
      remote_total: 533,
      remote_totals_by_remote: { origin: 533 },
      truncated: false,
    };
    const parsed = parseBranchList(payload);
    expect(parsed.failed).toBe(false);
    expect(parsed.branches).toHaveLength(2);
    expect(parsed.localTotal).toBe(1);
    expect(parsed.remoteTotal).toBe(533);
    expect(parsed.remoteTotalsByRemote).toEqual({ origin: 533 });
    expect(parsed.truncated).toBe(false);
  });

  it("treats a bare array as a failed read", () => {
    const parsed = parseBranchList([sampleBranch()]);
    expect(parsed.failed).toBe(true);
    expect(parsed.branches).toEqual([]);
    expect(parsed.localTotal).toBe(0);
    expect(parsed.remoteTotal).toBe(0);
  });

  it("fails closed when required envelope fields are missing or malformed", () => {
    const base = branchListEnvelope([sampleBranch()]);
    expect(parseBranchList(null).failed).toBe(true);
    expect(parseBranchList({ ...base, local_total: -1 }).failed).toBe(true);
    expect(parseBranchList({ ...base, local_total: "1" }).failed).toBe(true);
    expect(parseBranchList({ ...base, remote_total: 1.5 }).failed).toBe(true);
    expect(parseBranchList({ ...base, truncated: "no" }).failed).toBe(true);
    expect(parseBranchList({ ...base, remote_totals_by_remote: [] }).failed).toBe(true);
    expect(parseBranchList({ ...base, remote_totals_by_remote: { origin: -2 } }).failed).toBe(true);
    expect(parseBranchList({ ...base, branches: [{ name: 42 }] }).failed).toBe(true);
  });

  it("compares BranchCounts structurally via branchCountsEqual", () => {
    const a = { localTotal: 2, remoteTotal: 533, remoteTotalsByRemote: { origin: 533 }, branchesTruncated: false };
    const b = { localTotal: 2, remoteTotal: 533, remoteTotalsByRemote: { origin: 533 }, branchesTruncated: false };
    const c = { localTotal: 2, remoteTotal: 534, remoteTotalsByRemote: { origin: 534 }, branchesTruncated: false };
    expect(branchCountsEqual(a, b)).toBe(true);
    expect(branchCountsEqual(a, c)).toBe(false);
  });
});
