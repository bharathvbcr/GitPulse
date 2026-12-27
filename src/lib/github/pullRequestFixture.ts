// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { PullRequestInfo } from "./types";
import type { PullRequestRead } from "./pullRequestReads";

/** Test data only: one open pull request of this repository. */
export function pullRequestFixture(overrides: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number: 12,
    title: "Add search",
    state: "OPEN",
    head_ref: "feature/search",
    base_ref: "main",
    url: "https://github.com/o/r/pull/12",
    is_draft: false,
    ci_status: "success",
    created_at: "",
    updated_at: "",
    review_decision: "",
    first_review_at: "",
    head_oid: "a".repeat(40),
    ...overrides,
  };
}

export function readFixture(prs: readonly PullRequestInfo[], overrides: Partial<PullRequestRead> = {}): PullRequestRead {
  return { prs, at: 2, startedAt: 1, truncated: false, host: "github.com", owner: "o", repo: "r", remote: "origin", ...overrides };
}
