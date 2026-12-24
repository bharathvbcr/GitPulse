// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The query as History builds it: no injected fetch or error reporter. */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { getSuspects } from "./client";
import { reportPanelError } from "../diagnostics/report";
import { createSuspectsQuery, evidenceTitle, evidenceTone, topSuspectScore } from "./suspectsQuery";

vi.mock("./client", () => ({ getSuspects: vi.fn() }));
vi.mock("../diagnostics/report", () => ({ reportPanelError: vi.fn() }));

beforeEach(() => { vi.clearAllMocks(); });

describe("suspects defaults", () => {
  it("asks the codeintel client with the trimmed question, and records and shows a failure", async () => {
    const failure = new Error("index is stale");
    vi.mocked(getSuspects).mockRejectedValueOnce(failure);
    const query = createSuspectsQuery();
    query.setInputs({ symptom: "  parse_line  ", since: " v1 ", depth: 2 });
    query.bindRepo("/repo");
    query.setInputs({ symptom: "  parse_line  ", since: " v1 ", depth: 2 });
    await query.run("/repo");
    expect(getSuspects).toHaveBeenCalledWith("/repo", "parse_line", "v1", 2);
    expect(reportPanelError).toHaveBeenCalledWith("suspects", failure);
    expect(get(query)).toMatchObject({ error: "index is stale", answer: null, loading: false });
  });
});

describe("evidence presentation", () => {
  it.each([
    ["body_changed", "danger", "changed the body"],
    ["moved_only", "warn", "without changing the body"],
    ["anything_else", "unknown", "Not the same as unchanged"],
  ])("tones and explains %s", (evidence, tone, title) => {
    expect(evidenceTone(evidence)).toBe(tone);
    expect(evidenceTitle(evidence)).toContain(title);
  });

  it("finds the top score, zero for no suspects", () => {
    expect(topSuspectScore([{ score: 2 }, { score: 9 }, { score: 4 }] as never)).toBe(9);
    expect(topSuspectScore([])).toBe(0);
  });
});
