// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import fixture from "../../trace/failureAnalysis.fixture.json";
import {
  parseFailureAnalysis,
  type FailureAnalysis,
  type FailureQuestion,
  type Suspect,
} from "../../trace/failureAnalysis";
import FailureAnswer from "./FailureAnswer.svelte";

const source = readFileSync(new URL("./FailureAnswer.svelte", import.meta.url), "utf8");
const analysis = (over: Partial<FailureAnalysis> = {}): FailureAnalysis => ({
  ...parseFailureAnalysis(structuredClone(fixture)),
  ...over,
});
const suspect = (over: Partial<Suspect>): Suspect => ({ ...analysis().suspects[0]!, ...over });

/** The markup, and its text with the tags taken out. */
function shown(answer: FailureQuestion["answer"], title = "Review") {
  const question = { campaignId: "camp-1", nodeId: "verify", title, answer };
  const { body } = render(FailureAnswer, {
    props: { id: "why-answer-camp-1", question, onclose: () => {}, onretry: () => {} },
  });
  const text = body.replace(/<!--[\s\S]*?-->/g, "").replace(/<[^>]+>/g, " ").replace(/\s+/g, " ");
  return { body, text };
}
const ready = (over: Partial<FailureAnalysis> = {}) => shown({ phase: "ready", analysis: analysis(over) });

describe("FailureAnswer", () => {
  it("compiles without warnings, accessibility ones included", () => {
    const { warnings } = compile(source, { generate: "client", filename: "FailureAnswer.svelte" });
    expect(warnings).toEqual([]);
  });

  it("is a named region whose status is announced", () => {
    const { body, text } = ready();
    expect(body).toMatch(/<section id="why-answer-camp-1"[^>]*aria-labelledby="why-answer-camp-1-title"/);
    expect(body).toMatch(/<h4 id="why-answer-camp-1-title"/);
    expect(text).toContain("Why “Review” did not pass");
    expect(body).toMatch(/<p role="status"[^>]*>3 suspects, 1 thing not observed\.</);
    expect(text).toContain("Close the answer about Review");
  });

  it("says that it is loading and shows nothing else", () => {
    const { body, text } = shown({ phase: "loading" });
    expect(body).toContain('aria-busy="true"');
    expect(text).toContain("Reading what was recorded about this step…");
    expect(text).not.toContain("Suspects");
  });

  it("shows an error as an alert with a way to ask again", () => {
    const { body, text } = shown({ phase: "error", message: "campaign camp-1 has no step verify" });
    expect(body).toContain('role="alert"');
    expect(text).toContain("campaign camp-1 has no step verify");
    expect(text).toContain("Try again");
    expect(text).not.toContain("Suspects");
  });

  it("does not read an absent ledger as nothing failed", () => {
    const nothing = { failure: null, suspects: [], suspects_total: 0, gaps: [], note: "no failure is recorded." };
    const without = ready({ ...nothing, available: false }).text;
    expect(without).toContain("Nothing could be examined: no failure is recorded.");
    expect(without).toContain("does not show that nothing failed");
    expect(ready(nothing).text).not.toContain("does not show that nothing failed");
    expect(without).not.toContain("Next experiment");
    expect(without).not.toContain("What was not observed");
    // The steps could not be read: what is known to be missing is still said.
    expect(ready({ failure: null, suspects: [] }).text).toContain("input prompt was not observed");
  });

  it("names the step, each suspect with its evidence, what was not observed and the next experiment", () => {
    const { text } = ready();
    expect(text).toContain("step 4 event:01K5JZ0000000000000000FA11");
    expect(text).toContain("Kind of error: schema validation");
    expect(text).toContain("1. Memory and instruction files high confidence Replays undecided");
    expect(text).toContain("changed here, after the last step that passed and before the failure");
    expect(text).toContain("the memory and instruction files changed.");
    expect(text).toContain("input prompt was not observed at the failed step");
    expect(text).toContain("For suspect 1: Replay the failed step with the memory and instruction files as before");
    expect(text).toContain("run at least 2 with this change and 3 without any change");
  });

  it("points a step that never ran to the one that stopped it, and asks for no replay of it", () => {
    const swap = "The failed step never ran, so there is nothing of it to replay. Ask about campaign:camp-1/impl instead.";
    const { text } = ready({
      failure: { ...analysis().failure!, never_ran: true },
      suspects: [suspect({ swap })],
      trials: [],
    });
    expect(text).toContain(swap);
    expect(text).not.toContain("run at least");
    expect(text).not.toContain("Run one");
    expect(text).not.toContain("Next experiment");
  });

  it("writes the analyzer's names as words, and leaves ids as they are", () => {
    const { text } = ready({
      suspects: [suspect({ evidence: ["the step failed with the error class command_failed"] })],
      gaps: ["input tool_schema was not observed at the failed step", "msg:a_b is named as a cause and was not found"],
    });
    expect(text).toContain("error class command failed");
    expect(text).toContain("input tool schema was not observed");
    expect(text).toContain("msg:a_b is named");
  });

  it("presents suspects as leads, whatever the replays say", () => {
    for (const status of ["suspected", "supported", "refuted"] as const) {
      const { text } = ready({ suspects: [suspect({ status })] });
      expect(text, status).toContain("These are leads, not a proven cause.");
      expect(text, status).not.toMatch(/the cause is|root cause|caused by/i);
    }
    const settled = ready({
      suspects: [suspect({ status: "supported" }), suspect({ status: "refuted", category: "code" })],
      trials: [],
    }).text;
    expect(settled).toContain("high confidence Supported by replays");
    expect(settled).toContain("2. Code it started from high confidence Refuted by replays");
    expect(settled).toContain("none is left to test");
  });

  it("does not read an answer without suspects as no cause", () => {
    const { text } = ready({ suspects: [], suspects_total: 0, trials: [] });
    expect(text).toContain("That does not mean there is no cause");
    expect(text).not.toContain("Next experiment");
  });

  it("says when the transcripts were read, and that later steps may be missing when that is long ago", () => {
    const { ledger } = analysis();
    const fresh = ready();
    expect(fresh.body).toContain('<time datetime="2026-09-21T14:19:00.000Z">');
    expect(fresh.text).toContain("Waylode last read the agents' transcripts on");
    expect(fresh.text).not.toContain("may be missing here");
    const old = ready({ ledger: { ...ledger, stale: true, stale_reason: "old" } }).text;
    expect(old).toContain("What an agent did after that may be missing here.");
    // The time of the newest row is not when the transcripts were read.
    const never = ready({ ledger: { ...ledger, stale: true, last_catch_up_basis: "newest_row" } });
    expect(never.text).toContain("No finished read of the agents' transcripts is recorded");
    expect(never.body).not.toContain("2026-09-21T14:19:00.000Z");
    expect(ready({ available: false, failure: null }).body).not.toContain("failure-answer-age");
  });

  it("says what was cut, and by how much", () => {
    const { body, text } = ready({
      truncated: true,
      suspects: [suspect({ evidence_total: 8 })],
      gaps_total: 20,
    });
    expect(body).toContain('data-testid="failure-answer-cut"');
    expect(text).toContain("1 of 8 reasons are shown.");
    expect(text).toContain("1 of 3 suspects are shown.");
    expect(text).toContain("1 of 20 gaps are shown.");
    expect(ready().body).not.toContain("failure-answer-cut");
  });

  it("shows recorded text as text, with unseen characters written out", () => {
    const { body } = ready({ suspects: [suspect({ label: "<img src=x>\u202e" })] });
    expect(body).not.toContain("<img");
    expect(body).toContain("&lt;img src=x>\\u{202e}");
    expect(shown({ phase: "loading" }, "a\u202eb").body).toContain("a\\u{202e}b");
  });
});
