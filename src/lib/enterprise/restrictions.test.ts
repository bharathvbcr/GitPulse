// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { settingRestriction, updateRestriction } from "./restrictions";
import { policyStatus } from "./testStatus";
import { postureLabel } from "./types";

const path = "/etc/waylode/policy.json";

describe("updateRestriction", () => {
  it("restricts nothing without a policy, or with one that leaves updates alone", () => {
    for (const status of [null, policyStatus(), policyStatus({ state: "unsupported" }), policyStatus({ state: "managed", path })]) {
      expect(updateRestriction(status)).toEqual({ updatesOff: false, channelLocked: false, reason: "" });
    }
  });

  it("blocks updates and the channel under a rejected policy, whatever its other fields say", () => {
    const got = updateRestriction(policyStatus({ state: "rejected", path, reason: "not root-owned" }));
    expect(got).toMatchObject({ updatesOff: true, channelLocked: true });
    expect(got.reason).toBe(
      `Couldn't verify the policy file: not root-owned. Updates are blocked until an administrator fixes it.`,
    );
    expect(updateRestriction(policyStatus({ state: "rejected" })).reason).toBe(
      "Couldn't verify the policy file. Updates are blocked until an administrator fixes it.",
    );
  });

  it("turns updates off ahead of a pin, and a pin alone only fixes the channel", () => {
    const managed = { state: "managed", path, pinned_channel: "oss-beta" } as const;
    expect(updateRestriction(policyStatus({ ...managed, updates_disabled: true }))).toEqual({
      updatesOff: true,
      channelLocked: true,
      reason: `Updates are turned off in ${path}.`,
    });
    expect(updateRestriction(policyStatus(managed))).toEqual({
      updatesOff: false,
      channelLocked: true,
      reason: `The release channel is fixed to oss-beta in ${path}.`,
    });
  });
});

describe("settingRestriction", () => {
  const lock = { path: "manvi_pr_review", label: "Pull request reviews by Manvi", value: "false" };

  it("names only a setting the policy locks, and freezes every one under a rejected policy", () => {
    const managed = policyStatus({ state: "managed", path, locked_settings: [lock] });
    expect(settingRestriction(managed, "manvi_pr_review")).toBe("Turned off by your organization.");
    expect(settingRestriction(managed, "ai_review_ended_runs")).toBe("");
    for (const status of [null, policyStatus(), policyStatus({ state: "managed", path })]) {
      expect(settingRestriction(status, "manvi_pr_review")).toBe("");
    }
    expect(settingRestriction(policyStatus({ state: "rejected" }), "manvi_pr_review")).toContain("can't be changed");
  });
});

describe("postureLabel", () => {
  it("names a known level and passes an unknown one through", () => {
    expect(postureLabel("contained")).toBe("Contained");
    expect(postureLabel("vault")).toBe("vault");
  });
});
