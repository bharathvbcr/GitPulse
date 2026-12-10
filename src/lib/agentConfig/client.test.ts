import { describe, expect, it } from "vitest";
import {
  buildUnifiedDiff,
  renderPromptPreview,
  validateCustomPrompt,
  type CustomPromptTemplate,
} from "./client";

describe("agentConfig client pure helpers", () => {
  it("builds unified diff with headers and +/- lines", () => {
    const diff = buildUnifiedDiff("CLAUDE.md", "line1\nold\n", "line1\nnew\n");
    expect(diff).toContain("--- a/CLAUDE.md");
    expect(diff).toContain("+++ b/CLAUDE.md");
    expect(diff).toContain("-old");
    expect(diff).toContain("+new");
    expect(buildUnifiedDiff("CLAUDE.md", "same\n", "same\n")).toBe("");
  });

  it("renders prompt template placeholders cleanly", () => {
    const rendered = renderPromptPreview(
      "Review {{branch}} targeting {{base}}.",
      { branch: "feat/sync", base: "main" },
    );
    expect(rendered).toBe("Review feat/sync targeting main.");

    const missing = renderPromptPreview("Review {{branch}}.", {});
    expect(missing).toBe("Review {{branch}}.");
  });

  it("validates custom prompt slugs, built-in collisions, and required body", () => {
    const valid: CustomPromptTemplate = {
      name: "pr-review",
      title: "PR Review",
      description: "Checklist",
      template: "Inspect {{branch}}",
      arguments: [{ name: "branch", description: "Branch", required: true }],
    };
    expect(validateCustomPrompt(valid, ["review-diff"])).toBeNull();
    expect(validateCustomPrompt({ ...valid, name: "review-diff" }, ["review-diff"])).toContain(
      "built-in",
    );
    expect(validateCustomPrompt({ ...valid, name: "Bad Name!" }, [])).toContain("letters");
    expect(validateCustomPrompt({ ...valid, template: "   " }, [])).toContain("empty");
  });
});
