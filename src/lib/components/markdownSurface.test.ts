import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "svelte/compiler";
import { describe, expect, it } from "vitest";

const COMPONENTS = fileURLToPath(new URL("./", import.meta.url));

function readComponent(relPath: string): string {
  return readFileSync(join(COMPONENTS, relPath), "utf8");
}

const SURFACES = [
  "github/PullRequestDetail.svelte",
  "CommitDetails.svelte",
  "HealthPanel.svelte",
  "CoverageViewer.svelte",
  "TaskRefine.svelte",
  "QuickEnhanceSheet.svelte",
  "AgentInbox.svelte",
  "mavi/MaviQuestion.svelte",
  "mavi/MaviTimeline.svelte",
  "TaskEditor.svelte",
  "TaskManviAssist.svelte",
] as const;

describe("shared MarkdownBody surface rollout", () => {
  it.each(SURFACES)("renders Markdown via MarkdownBody and compiles cleanly: %s", (relPath) => {
    const source = readComponent(relPath);
    expect(source).toContain("MarkdownBody");
    const { warnings } = compile(source, { generate: "client", filename: relPath });
    const realWarnings = warnings.filter((w) => w.code !== "css-unused-selector");
    expect(realWarnings, relPath).toEqual([]);
  });

  it("removes select-all from CoverageViewer AI analysis output", () => {
    const source = readComponent("CoverageViewer.svelte");
    expect(source).toContain("<MarkdownBody source={aiGeneration.text}");
    expect(source).not.toMatch(/select-all[^>]*aiGeneration\.text/);
  });

  it("keeps AgentInbox review diff as raw pre/code while rendering prose via MarkdownBody", () => {
    const source = readComponent("AgentInbox.svelte");
    expect(source).toContain('<pre class="review-diff"><code>{currentAsk.diff}</code></pre>');
    expect(source).toContain("source={msg.body}");
  });

  it("streams MaviTimeline assistant replies through MarkdownBody with streaming enabled", () => {
    const source = readComponent("mavi/MaviTimeline.svelte");
    expect(source).toContain("streaming={isStreaming}");
    expect(source).toContain("source={parts.body}");
    expect(source).toContain("source={row.item.text}");
  });

  it("provides Write and Preview tabs around draft.description in TaskEditor", () => {
    const source = readComponent("TaskEditor.svelte");
    expect(source).toContain('data-testid="task-description-write-tab"');
    expect(source).toContain('data-testid="task-description-preview-tab"');
    expect(source).toContain("<MarkdownBody source={draft.description}");
  });

  it("provides Formatted and Raw proposal toggles in TaskManviAssist", () => {
    const source = readComponent("TaskManviAssist.svelte");
    expect(source).toContain('data-testid="task-assist-view-formatted"');
    expect(source).toContain('data-testid="task-assist-view-raw"');
    expect(source).toContain("source={proposal.proposed[field]}");
  });
});
