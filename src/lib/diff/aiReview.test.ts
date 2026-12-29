// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { AiReadiness } from "../stores/harnessStore";
import {
  cloudReviewQuestion,
  findingPlace,
  requestAiReview,
  reviewTargetKey,
  skippedNote,
  type AiReviewFinding,
} from "./aiReview";

const cloud = { ready: true, target: "cloud", model: "claude-opus-5-5", reason: "" } as AiReadiness;
const local = { ready: true, target: "local", model: "qwen", reason: "" } as AiReadiness;

const finding = (over: Partial<AiReviewFinding>): AiReviewFinding => ({
  id: "finding-0",
  file_path: "src/a.ts",
  start_line: 12,
  end_line: 14,
  side: "new",
  severity: "high",
  category: "bug",
  title: "t",
  body: "",
  suggestion: null,
  anchor: "line",
  ...over,
});

describe("requestAiReview", () => {
  it("asks before every cloud review, naming the model, and passes on the model agreed to", async () => {
    const ask = vi.fn(async () => true);
    const send = vi.fn(async () => "review");
    expect(await requestAiReview(cloud, ask, send)).toBe("review");
    await requestAiReview(cloud, ask, send);
    expect(ask).toHaveBeenCalledTimes(2);
    expect(send).toHaveBeenCalledWith("claude-opus-5-5");
    const { message } = cloudReviewQuestion(cloud);
    expect(message).toContain("claude-opus-5-5 (Claude API, via Manvi)");
    expect(message).toContain("uses your credits");
  });

  it("sends nothing when the question is declined", async () => {
    const send = vi.fn(async () => "review");
    expect(await requestAiReview(cloud, async () => false, send)).toBeNull();
    expect(send).not.toHaveBeenCalled();
  });

  it("runs a local review on the click, confirming no cloud model", async () => {
    const ask = vi.fn(async () => false);
    const send = vi.fn(async () => "review");
    expect(await requestAiReview(local, ask, send)).toBe("review");
    expect(ask).not.toHaveBeenCalled();
    expect(send).toHaveBeenCalledWith(null);
  });
});

describe("what a review says", () => {
  it("names a place only as exactly as it was confirmed", () => {
    expect(findingPlace(finding({}))).toBe("src/a.ts:12-14");
    expect(findingPlace(finding({ end_line: 12, side: "old" }))).toBe("src/a.ts:12 (removed)");
    expect(findingPlace(finding({ anchor: "file", start_line: null }))).toBe("src/a.ts");
    expect(findingPlace(finding({ anchor: "general", file_path: "" }))).toBe("General");
  });

  it("says which files were not reviewed, and how many", () => {
    expect(skippedNote({ skipped_files: [], skipped_total: 0 })).toBe("");
    expect(skippedNote({ skipped_files: ["a", "b", "c"], skipped_total: 9 }, 2)).toBe(
      "Not reviewed: a, b and 7 more files.",
    );
  });

  it("keys a review by repository and diff", () => {
    const at = (head_oid: string) => reviewTargetKey("/r", { kind: "pull_request", number: 1, head_oid });
    expect(at("a")).not.toBe(at("b"));
    expect(reviewTargetKey("/r", { kind: "working_tree" })).not.toBe(reviewTargetKey("/s", { kind: "working_tree" }));
  });
});
