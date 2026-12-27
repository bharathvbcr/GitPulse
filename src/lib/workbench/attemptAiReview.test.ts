// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import type { AiReadiness } from "../stores/harnessStore";
import {
  automaticReviewNote,
  automaticReviewQuestion,
  isPending,
  setAutomaticAiReview,
  startAttemptAiReview,
} from "./attemptAiReview";

vi.mock("../ipc/invoke", async (original) => ({ ...(await original<object>()), invoke: vi.fn() }));
const native = vi.mocked(invoke);
const cloud = { ready: true, target: "cloud", via: "manvi", model: "claude-opus-5-5", reason: "" } as AiReadiness;
const local = { ready: true, target: "local", via: "loopback", model: "qwen", reason: "" } as AiReadiness;
const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");

beforeEach(() => native.mockReset());

describe("automatic AI review", () => {
  it("saves nothing when the cloud question is declined", async () => {
    expect(await setAutomaticAiReview("/repo", true, cloud, null, async () => false)).toBe(false);
    expect(native).not.toHaveBeenCalled();
  });

  it("turns on with the cloud model that was named and agreed to", async () => {
    const ask = vi.fn(async () => true);
    expect(await setAutomaticAiReview("/repo", true, cloud, null, ask)).toBe(true);
    expect(ask).toHaveBeenCalledTimes(1);
    expect(automaticReviewQuestion(cloud).message).toContain("claude-opus-5-5 (Claude API, via Manvi)");
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_ai_review_settings_save", {
      repoPath: "/repo",
      enabled: true,
      confirmedModel: "claude-opus-5-5",
      baseUrl: null,
      model: null,
    });
  });

  it("asks nothing for a local model or for turning it off", async () => {
    const ask = vi.fn(async () => true);
    const saved = { base_url: "http://127.0.0.1:8080", model: "qwen" };
    await setAutomaticAiReview("/repo", true, local, saved, ask);
    expect(native.mock.lastCall?.[1]).toMatchObject({ confirmedModel: null, baseUrl: saved.base_url, model: "qwen" });
    await setAutomaticAiReview("/repo", false, cloud, null, ask);
    expect(native.mock.lastCall?.[1]).toMatchObject({ enabled: false, confirmedModel: null });
    expect(ask).not.toHaveBeenCalled();
  });

  it("names the destination that was confirmed, not the current one, and what the cap does not cover", () => {
    const confirmed = { provider: "anthropic", model: "claude-old", destination: "Claude API via Manvi" };
    const note = automaticReviewNote(confirmed, local);
    expect(note).toContain("claude-old (Claude API via Manvi)");
    expect(note).toContain("not counted toward that cap");
    expect(automaticReviewNote(null, cloud)).toContain("claude-opus-5-5 (Claude API, via Manvi)");
    expect(automaticReviewNote(null, local)).not.toContain("paid");
  });
});

describe("one run's AI review", () => {
  it("passes on the confirmed model and polls only while a review is on its way", async () => {
    await startAttemptAiReview("run", "claude-opus-5-5", null);
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_ai_review_start", {
      runId: "run",
      confirmedModel: "claude-opus-5-5",
      baseUrl: null,
      model: null,
    });
    expect([null, "queued", "running", "done", "failed"].map((status) => isPending({ status } as never))).toEqual([
      false,
      true,
      true,
      false,
      false,
    ]);
    expect(isPending(null)).toBe(false);
  });

  it("is off until read as on, says it decides nothing, and stops polling when closed", () => {
    const panel = read("../components/AttemptAiReview.svelte");
    expect(panel).toContain("checked={view?.automatic != null}");
    expect(panel).toContain('settingRestriction($enterprisePolicyStore.status, "ai_review_ended_runs")');
    expect(panel).toContain('disabled={managed !== "" || busy');
    expect(panel).toContain("AI findings never allow or block a merge.");
    expect(panel).toContain("isPending(view) ? setTimeout(");
    expect(panel).toContain("if (timer !== null) clearTimeout(timer);");
    // A refused model is read again, or the next question names the old one.
    expect(panel).toContain('next?.status === "failed") void harnessStore.refreshAi();');
    expect(read("../components/AttemptReview.svelte")).toContain("<AttemptAiReview {run} range={view} onjump={viewDiff} />");
  });
});
