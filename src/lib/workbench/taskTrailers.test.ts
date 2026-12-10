import { describe, expect, it } from "vitest";
import { appendTaskTrailers, extractLinkedIssueNumber } from "./taskTrailers";

describe("taskTrailers", () => {
  it("extracts linked issue number from core issue labels and title", () => {
    expect(extractLinkedIssueNumber({ title: "Fix bug", labels: ["issue-42"] })).toBe(42);
    expect(extractLinkedIssueNumber({ title: "[#108] Fix parser", labels: [] })).toBe(108);
    expect(extractLinkedIssueNumber({ title: "No issue", labels: ["bug"] })).toBeNull();
    expect(extractLinkedIssueNumber(null)).toBeNull();
  });

  it("appends Task and Fixes trailers with proper spacing", () => {
    expect(appendTaskTrailers("feat: add parity", { taskId: "TSK-1", issueNumber: 42 })).toBe(
      "feat: add parity\n\nTask: TSK-1\nFixes #42",
    );
    expect(
      appendTaskTrailers("feat: add parity\n\nSigned-off-by: Dev <dev@example.com>", {
        taskId: "TSK-1",
      }),
    ).toBe("feat: add parity\n\nSigned-off-by: Dev <dev@example.com>\nTask: TSK-1");
  });

  it("reconciles conflicting Task trailer when amending in a differently bound worktree", () => {
    const amended = appendTaskTrailers("feat: update\n\nTask: TSK-OLD\nSigned-off-by: Dev", {
      taskId: "TSK-NEW",
    });
    expect(amended).toBe("feat: update\n\nTask: TSK-NEW\nSigned-off-by: Dev");
    expect(amended.match(/^Task:/gm)?.length).toBe(1);
  });

  it("runs in linear time on pathological repeated key-value lines (no ReDoS)", () => {
    const start = performance.now();
    const input = `subject\n\n${"A: a ".repeat(40)}\nx`;
    const result = appendTaskTrailers(input, { taskId: "TSK-9" });
    const elapsedMs = performance.now() - start;
    expect(result).toBe(`${input}\n\nTask: TSK-9`);
    expect(elapsedMs).toBeLessThan(200);
  });
});
