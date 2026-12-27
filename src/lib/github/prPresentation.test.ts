// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { authorName, ciFact, mergeFact, pullRequestLine, reviewFact, stateFact } from "./prPresentation";
import type { PullRequestInfo } from "./types";

const pr: PullRequestInfo = {
  number: 12, title: "t", state: "OPEN", head_ref: "feat", base_ref: "main", url: "u", is_draft: false,
  ci_status: "failure", created_at: "", updated_at: "", review_decision: "", first_review_at: "",
};

describe("pull request facts", () => {
  it("never reads an unrecognised value as a pass", () => {
    for (const odd of ["", "startup_failure", undefined, null]) expect(ciFact(odd).tone).toBe("unknown");
    expect(mergeFact("UNKNOWN", "UNKNOWN").tone).toBe("unknown");
    expect(mergeFact("", "").tone).toBe("unknown");
    expect(stateFact("odd").tone).toBe("unknown");
    expect(reviewFact({ review_decision: "NEW_STATE" })?.tone).toBe("unknown");
  });

  it("tones each check state", () => {
    expect(["success", "FAILURE", "pending", "none"].map((s) => ciFact(s).tone)).toEqual(["ok", "danger", "warn", "neutral"]);
  });

  it("says a review with changes requested is not a good sign, and a bare review is only neutral", () => {
    const first_review_at = "2026-01-01T00:00:00Z";
    expect(reviewFact({ review_decision: "CHANGES_REQUESTED", first_review_at })).toEqual({ label: "Changes requested", tone: "danger" });
    expect(reviewFact({ review_decision: "", first_review_at })).toEqual({ label: "Reviewed", tone: "neutral" });
    expect(reviewFact({ review_decision: "APPROVED" })?.tone).toBe("ok");
    expect(reviewFact({ review_decision: "REVIEW_REQUIRED" })?.tone).toBe("warn");
    expect(reviewFact({ review_decision: "REVIEW_REQUIRED", is_draft: true })?.tone).toBe("neutral");
    expect(reviewFact({ review_decision: "" })).toBeNull();
  });

  it("puts a conflict ahead of whatever the merge state says", () => {
    expect(mergeFact("CONFLICTING", "CLEAN").tone).toBe("danger");
    expect(["CLEAN", "HAS_HOOKS", "DIRTY", "BLOCKED", "BEHIND", "UNSTABLE", "DRAFT"].map((s) => mergeFact("MERGEABLE", s).tone))
      .toEqual(["ok", "ok", "danger", "warn", "warn", "warn", "neutral"]);
  });

  it("names the state", () => {
    expect(["OPEN", "merged", "CLOSED"].map((s) => stateFact(s).label)).toEqual(["Open", "Merged", "Closed"]);
    expect(stateFact("OPEN", true).label).toBe("Draft");
  });

  it("reads as one line", () => {
    expect(pullRequestLine(pr)).toBe("Pull request #12, checks failing");
    expect(pullRequestLine({ ...pr, is_draft: true, review_decision: "APPROVED" })).toBe("Draft pull request #12, checks failing, approved");
  });
});

describe("authorName", () => {
  it("names an app without gh's prefix, and leaves a person alone", () => {
    expect(authorName("app/renovate")).toBe("renovate");
    expect(authorName("ada")).toBe("ada");
    expect(authorName(undefined)).toBe("");
  });
});
