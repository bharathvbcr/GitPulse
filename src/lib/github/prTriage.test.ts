import { describe, expect, it } from "vitest";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import { buildPrTriageQueue, formatTriageBlockersForAgent, isFailingPrCheck } from "./prTriage";
import type { PullRequestCheck, PullRequestReviewThread } from "./types";

describe("prTriage", () => {
  it("prioritizes failing CI checks, unresolved review threads, and local drafts", () => {
    const checks: PullRequestCheck[] = [
      {
        name: "lint",
        status: "COMPLETED",
        conclusion: "SUCCESS",
        state: "",
        details_url: "",
        workflow_name: "CI",
      },
      {
        name: "cargo test",
        status: "COMPLETED",
        conclusion: "FAILURE",
        state: "",
        details_url: "https://github.com/acme/app/actions/runs/99",
        workflow_name: "CI",
      },
    ];
    const threads: PullRequestReviewThread[] = [
      {
        id: "t-resolved",
        is_resolved: true,
        is_outdated: false,
        path: "src/ok.ts",
        line: 5,
        original_line: 5,
        diff_side: "RIGHT",
        comments: [{ id: "c1", author: "ada", body: "Resolved", created_at: "", url: "" }],
      },
      {
        id: "t-open",
        is_resolved: false,
        is_outdated: false,
        path: "src/auth.ts",
        line: 42,
        original_line: 42,
        diff_side: "RIGHT",
        comments: [{ id: "c2", author: "linus", body: "Guard against null token", created_at: "", url: "" }],
      },
    ];

    const queue = buildPrTriageQueue({
      checks,
      threads,
      localComments: [
        {
          id: "draft-1",
          scopeKey: "pr:/r:7",
          filePath: "src/ui.svelte",
          startLine: 18,
          endLine: 20,
          side: "new",
          snippet: "+const x = 1;",
          note: "Extract constant",
          createdAt: 1,
        },
      ],
    });

    expect(isFailingPrCheck(checks[0])).toBe(false);
    expect(isFailingPrCheck(checks[1])).toBe(true);
    expect(queue.map((b) => b.kind)).toEqual(["ci_check", "review_thread", "local_draft"]);
    expect(queue[0].title).toBe("CI / cargo test");
    expect(queue[1].filePath).toBe("src/auth.ts");
    expect(queue[1].line).toBe(42);
    expect(queue[2].title).toBe("src/ui.svelte:18-20");
  });

  it("formats selected blockers within AGENT_MESSAGE_MAX_BYTES and strips control chars", () => {
    const huge = "x".repeat(AGENT_MESSAGE_MAX_BYTES);
    const blockers = buildPrTriageQueue({
      checks: [
        {
          name: "unit-tests",
          status: "COMPLETED",
          conclusion: "FAILURE",
          state: "",
          details_url: "",
          workflow_name: "CI",
        },
      ],
      threads: [
        {
          id: "t-1",
          is_resolved: false,
          is_outdated: false,
          path: "src/main.rs",
          line: 12,
          original_line: 12,
          diff_side: "RIGHT",
          comments: [{ id: "c1", author: "rev", body: `Fix\u0007 this`, created_at: "", url: "" }],
        },
        {
          id: "t-2",
          is_resolved: false,
          is_outdated: false,
          path: "src/huge.rs",
          line: 99,
          original_line: 99,
          diff_side: "RIGHT",
          comments: [{ id: "c2", author: "rev", body: huge, created_at: "", url: "" }],
        },
      ],
      localComments: [],
    });

    const prompt = formatTriageBlockersForAgent(blockers, {
      prNumber: 42,
      title: "Fix auth",
      headRef: "feat/auth",
    });
    expect(new TextEncoder().encode(prompt).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(prompt).toContain("PR #42");
    expect(prompt).toContain("CI / unit-tests");
    expect(prompt).toContain("src/main.rs:12");
    expect(prompt).not.toContain("\u0007");
  });
});
