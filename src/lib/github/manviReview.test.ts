// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import type { AiReadiness } from "../stores/harnessStore";
import { coverageNote, findingPlace, manviReviewQuestion, manviReviewTarget, recommendationChip, requestManviReview } from "./manviReview";

vi.mock("../ipc/invoke", async (original) => ({ ...(await original<object>()), invoke: vi.fn() }));
const native = vi.mocked(invoke);
const cloud = { ready: true, target: "cloud", via: "manvi", model: "claude-opus-5-5", reason: "" } as AiReadiness;
const pull = { repoPath: "/repo", number: 7, headOid: "a".repeat(40) };

beforeEach(() => native.mockReset());

describe("requestManviReview", () => {
  it("sends nothing when the question is declined", async () => {
    expect(await requestManviReview(pull, cloud, async () => false)).toBeNull();
    expect(native).not.toHaveBeenCalled();
  });

  it("asks every time, then names the confirmed model to the backend", async () => {
    const ask = vi.fn(async () => true);
    await requestManviReview(pull, cloud, ask);
    await requestManviReview(pull, cloud, ask);
    expect(ask).toHaveBeenCalledTimes(2);
    expect(native).toHaveBeenLastCalledWith("cmd_github_manvi_review", {
      ...pull,
      consent: true,
      confirmed: { provider: "anthropic_api", model: "claude-opus-5-5" },
    });
    const { message } = manviReviewQuestion(7, cloud);
    expect(message).toContain("claude-opus-5-5 (Claude API, via Manvi)");
    expect(message).toContain("asks Manvi to stop at $0.50");
  });

  it("asks nothing while Manvi has no model of its own to offer", async () => {
    const ask = vi.fn(async () => true);
    const loopback = { ...cloud, target: "local", via: "loopback" } as AiReadiness;
    expect(await requestManviReview(pull, loopback, ask)).toBeNull();
    expect(await requestManviReview(pull, { ...cloud, ready: false }, ask)).toBeNull();
    expect(ask).not.toHaveBeenCalled();
    expect(manviReviewTarget({ ...cloud, target: "local" })).toEqual({ provider: "loopback", model: "claude-opus-5-5" });
  });
});

describe("what a review says", () => {
  it("never turns a missing or unknown recommendation into a good one", () => {
    expect(recommendationChip("no_concerns_found").tone).toBe("ok");
    expect(recommendationChip(null).tone).toBe("unknown");
    expect(recommendationChip("ship_it").tone).toBe("unknown");
  });

  it("follows a finding only to a line of the commit on screen", () => {
    const finding = { severity: "high", summary: "Bad", note: "", quote: "", persona: "", path: "a.ts", line: 3, line_at_head: true } as const;
    expect(findingPlace(finding)).toEqual({ path: "a.ts", line: 3 });
    expect(findingPlace({ ...finding, line_at_head: false })).toBeNull();
    expect(findingPlace({ ...finding, line: null })).toBeNull();
    expect(findingPlace({ ...finding, path: "" })).toBeNull();
  });

  it("says a cost only when Manvi gave one", () => {
    expect(coverageNote({ files_reviewed: 1, spent_usd: 0.12 })).toBe("Read 1 file. Manvi reports $0.12 spent.");
    expect(coverageNote({ files_reviewed: 2, spent_usd: null })).toBe("Read 2 files. Manvi did not say what it cost.");
  });
});
