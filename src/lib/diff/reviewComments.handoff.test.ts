import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  dispatchCiFailureToAgent,
  dispatchGitHubReviewThreadsToAgent,
  formatCiFailureForAgent,
  formatGitHubReviewThreadsForAgent,
  formatThreadLocation,
} from "./reviewComments";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import type { PullRequestReviewThread, RunFailedLogSnippet } from "../github/types";

const encoder = new TextEncoder();

function sampleThread(overrides: Partial<PullRequestReviewThread> = {}): PullRequestReviewThread {
  return {
    id: "PRRT_kwDO1",
    path: "src/auth.ts",
    line: 42,
    original_line: 40,
    is_resolved: false,
    is_outdated: false,
    comments: [
      {
        id: "PRRC_1",
        author: "alice",
        body: "Please handle expired tokens explicitly.",
        created_at: "2026-10-01T12:00:00Z",
        url: "https://github.com/acme/repo/pull/7#discussion_r1",
      },
    ],
    ...overrides,
  };
}

describe("GitHub review thread & CI failure prompt formatters", () => {
  it("formats review threads with file path, line anchor, author, and comment body", () => {
    const prompt = formatGitHubReviewThreadsForAgent([sampleThread()], {
      prNumber: 7,
      prTitle: "Harden auth flow",
    });
    expect(prompt).toContain("PR #7 (Harden auth flow)");
    expect(prompt).toContain("1. src/auth.ts:42");
    expect(prompt).toContain("@alice: Please handle expired tokens explicitly.");
    expect(encoder.encode(prompt).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
  });

  it("falls back to original_line or path when line is absent", () => {
    expect(formatThreadLocation(sampleThread({ line: null, original_line: 19 }))).toBe("src/auth.ts:19");
    expect(formatThreadLocation(sampleThread({ line: null, original_line: null }))).toBe("src/auth.ts");
  });

  it("caps oversized review threads strictly to AGENT_MESSAGE_MAX_BYTES", () => {
    const hugeThreads = Array.from({ length: 40 }, (_, idx) =>
      sampleThread({
        id: `PRRT_${idx}`,
        path: `src/file_${idx}.ts`,
        line: idx + 1,
        comments: [
          {
            id: `PRRC_${idx}`,
            author: "bob",
            body: "x".repeat(2000),
            created_at: "2026-10-01T12:00:00Z",
            url: "",
          },
        ],
      }),
    );
    const prompt = formatGitHubReviewThreadsForAgent(hugeThreads, { prNumber: 12 });
    expect(encoder.encode(prompt).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(prompt).toContain("omitted due to prompt size limit");

    const singleHuge = formatGitHubReviewThreadsForAgent(
      [
        sampleThread({
          comments: [
            {
              id: "PRRC_huge",
              author: "bob",
              body: "é".repeat(AGENT_MESSAGE_MAX_BYTES),
              created_at: "",
              url: "",
            },
          ],
        }),
      ],
      { prNumber: 12 },
    );
    expect(encoder.encode(singleHuge).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(singleHuge).toContain("… [truncated]");
  });

  it("formats framed CI failure snippets within AGENT_MESSAGE_MAX_BYTES and preserves end delimiter", () => {
    const snippet: RunFailedLogSnippet = {
      run_id: 9001,
      framed_text: `<<<UNTRUSTED_CI_LOG_BEGIN>>>\n${"error: test failed\n".repeat(2000)}<<<UNTRUSTED_CI_LOG_END>>>`,
      stripped_bidi_and_control: 1,
      redacted_secrets: 2,
      truncated: true,
      kept_lines: 2000,
    };
    const prompt = formatCiFailureForAgent({
      runId: 9001,
      workflowName: "CI",
      checkName: "test (ubuntu)",
      branch: "feat/checks",
      prNumber: 7,
      url: "https://github.com/acme/repo/actions/runs/9001",
      snippet,
    });
    expect(encoder.encode(prompt).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(prompt).toContain('failing CI check "test (ubuntu)"');
    expect(prompt).toContain("run #9001");
    expect(prompt).toContain("Failed CI logs were truncated");
    expect(prompt).toContain("Potential secrets were redacted");
    expect(prompt.endsWith("<<<UNTRUSTED_CI_LOG_END>>>")).toBe(true);
  });

  it("dispatches threads and CI failures to terminal agent or Mavi", async () => {
    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();

    const tRes = await dispatchGitHubReviewThreadsToAgent(
      [sampleThread()],
      { target: "terminal", checkout: "/repo", prNumber: 7 },
      { sendToTerminal, sendToMavi },
    );
    expect(tRes.sent).toBe(true);
    expect(sendToTerminal).toHaveBeenCalledTimes(1);

    const mRes = await dispatchCiFailureToAgent(
      { runId: 42, checkName: "unit-tests" },
      { target: "mavi", checkout: "/repo" },
      { sendToTerminal, sendToMavi },
    );
    expect(mRes.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledTimes(1);
    expect(sendToMavi.mock.calls[0]?.[0]).toContain("unit-tests");
  });

  it("wires Checks & Threads tab in PullRequestDetail and failed-run handoff in GitHubPanel", () => {
    const prDetail = readFileSync(
      new URL("../components/github/PullRequestDetail.svelte", import.meta.url),
      "utf8",
    );
    expect(prDetail).toContain('data-testid="pr-tab-checks"');
    expect(prDetail).toContain("cmd_github_pr_review_threads");
    expect(prDetail).toContain("cmd_github_run_failed_log");
    expect(prDetail).toContain('kind: "resolve_thread"');
    expect(prDetail).toContain('data-testid="pr-send-unresolved-threads"');
    expect(prDetail).toContain('data-testid="pr-thread-resolve"');

    const ghPanel = readFileSync(
      new URL("../components/GitHubPanel.svelte", import.meta.url),
      "utf8",
    );
    expect(ghPanel).toContain('run.outcome === "failed"');
    expect(ghPanel).toContain('data-testid="run-fix-in-agent"');
    expect(ghPanel).toContain('data-testid="run-send-to-mavi"');
    expect(ghPanel).toContain("cmd_github_run_failed_log");
  });
});
