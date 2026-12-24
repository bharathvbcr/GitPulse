// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

import { invoke } from "../ipc/invoke";
import {
  appleErrorCode,
  appleIntelligenceStatus,
  appleReady,
  draftWithApple,
  type AppleIntelligenceRequest,
  type AppleIntelligenceStatus,
} from "./appleIntelligence";

const invoked = vi.mocked(invoke);
beforeEach(() => void invoked.mockReset());

describe("appleIntelligenceStatus", () => {
  it("passes on what this Mac says", async () => {
    const status: AppleIntelligenceStatus = {
      compiled: true,
      state: "unavailable",
      reason: "model_not_ready",
      detail: "The model is still downloading.",
    };
    invoked.mockResolvedValue(status);
    expect(await appleIntelligenceStatus()).toEqual(status);
    expect(invoked).toHaveBeenCalledWith("cmd_apple_intelligence_status");
  });

  it.each([
    ["the command is not there", () => invoked.mockRejectedValue(new Error("unknown command"))],
    ["the answer is of another shape", () => invoked.mockResolvedValue({ state: "available" })],
    ["there is no answer", () => invoked.mockResolvedValue(null)],
  ])("reports a build without it, never one that is ready, when %s", async (_what, answer) => {
    answer();
    const status = await appleIntelligenceStatus();
    expect(status).toMatchObject({ compiled: false, reason: "not_compiled" });
    expect(appleReady(status)).toBe(false);
  });
});

describe("draftWithApple", () => {
  const request: AppleIntelligenceRequest = {
    kind: "draft",
    fields: ["title"],
    notes: "the list flickers",
    title: "",
    description: "",
    context: "Repository: app",
  };

  it("sends the request whole and answers the draft", async () => {
    const draft = { title: "Stop the list flickering", description: null, rationale: "from the notes" };
    invoked.mockResolvedValue(draft);
    expect(await draftWithApple(request)).toEqual(draft);
    expect(invoked).toHaveBeenCalledExactlyOnceWith("cmd_apple_intelligence_draft", { request });
  });

  it("lets a refusal through with its code", async () => {
    invoked.mockRejectedValue({ code: "guardrail", message: "The model refused this text." });
    const cause: unknown = await draftWithApple(request).catch((error: unknown) => error);
    expect(appleErrorCode(cause)).toBe("guardrail");
  });
});
