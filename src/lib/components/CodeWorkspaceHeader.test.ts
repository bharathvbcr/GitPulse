import { describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import CodeWorkspaceHeader, { type HeaderStatusPill } from "./CodeWorkspaceHeader.svelte";

const subbarSnippet = createRawSnippet(() => ({
  render: () => `<div data-test-subbar>controls</div>`,
}));

const actionsSnippet = createRawSnippet(() => ({
  render: () => `<button type="button" data-test-action>Save</button>`,
}));

describe("CodeWorkspaceHeader", () => {
  it("renders title, subtitle, and actions in a compact header bar", () => {
    const { body } = render(CodeWorkspaceHeader, {
      props: {
        title: "Resolve conflicts",
        subtitle: "src/lib/workspace.ts",
        actions: actionsSnippet,
      },
    });
    expect(body).toContain("Resolve conflicts");
    expect(body).toContain("src/lib/workspace.ts");
    expect(body).toContain("data-test-action");
    expect(body).not.toContain('data-testid="workspace-header-subbar"');
  });

  it("renders interactive status pills with attention dots, badges, and pressed states", () => {
    const pills: HeaderStatusPill[] = [
      {
        id: "impact",
        label: "Impact unavailable",
        tone: "warn",
        attention: true,
        active: false,
        testId: "diff-impact-pill",
      },
      {
        id: "merge",
        label: "Merge in progress",
        badge: 2,
        tone: "accent",
        attention: true,
        active: true,
        testId: "conflict-operation-pill",
      },
    ];
    const { body } = render(CodeWorkspaceHeader, {
      props: {
        title: "src/app.ts",
        statusPills: pills,
      },
    });
    expect(body).toContain('data-testid="diff-impact-pill"');
    expect(body).toContain("Impact unavailable");
    expect(body).toContain('data-tone="warn"');
    expect(body).toContain("data-attention-dot");
    expect(body).toContain('data-testid="conflict-operation-pill"');
    expect(body).toContain("Merge in progress");
    expect(body).toContain('aria-pressed="true"');
    expect(body).toContain('aria-pressed="false"');
    expect(body).toContain(">2<");
  });

  it("renders an optional second compact row when subbar snippet is provided", () => {
    const { body } = render(CodeWorkspaceHeader, {
      props: {
        title: "Uncommitted changes",
        subbar: subbarSnippet,
      },
    });
    expect(body).toContain('data-testid="workspace-header-subbar"');
    expect(body).toContain("data-test-subbar");
  });

  it("renders a clickable title button when onTitleClick is provided", () => {
    const { body } = render(CodeWorkspaceHeader, {
      props: {
        title: "src/main.ts",
        titleTooltip: "src/main.ts — click to copy",
        onTitleClick: () => {},
      },
    });
    expect(body).toContain("<button");
    expect(body).toContain('title="src/main.ts — click to copy"');
  });
});
