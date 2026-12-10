import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import WorkspaceInspectorDrawer, { type InspectorDrawerTab } from "./WorkspaceInspectorDrawer.svelte";
import { stripMarkupComments } from "../dom/markupText";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WorkspaceInspectorDrawer.svelte"),
  "utf8",
);

const bodySnippet = createRawSnippet<[string]>((getTab) => ({
  render: () => `<div data-test-panel="${getTab()}">panel:${getTab()}</div>`,
}));

describe("WorkspaceInspectorDrawer", () => {
  it("renders nothing when closed", () => {
    const { body } = render(WorkspaceInspectorDrawer, {
      props: {
        open: false,
        title: "Change impact",
        children: bodySnippet,
      },
    });
    expect(stripMarkupComments(body).trim()).toBe("");
  });

  it("renders a single-panel drawer with title, body, and close button when open", () => {
    const { body } = render(WorkspaceInspectorDrawer, {
      props: {
        open: true,
        title: "Change impact",
        children: bodySnippet,
      },
    });
    expect(body).toContain('data-testid="workspace-inspector-drawer"');
    expect(body).toContain("Change impact");
    expect(body).toContain('data-testid="inspector-close-btn"');
    expect(body).toContain('aria-label="Close inspector"');
    expect(body).toContain('data-test-panel=""');
  });

  it("renders a tablist with badges and selects the active tab", () => {
    const tabs: InspectorDrawerTab[] = [
      { id: "operation", label: "Merge", badge: 2, attention: true, tone: "warn" },
      { id: "whole-file", label: "Whole-file", tone: "accent" },
      { id: "proposals", label: "Proposals", badge: 1, attention: true, tone: "accent" },
    ];
    const { body } = render(WorkspaceInspectorDrawer, {
      props: {
        open: true,
        title: "Conflict tools",
        tabs,
        activeTab: "whole-file",
        children: bodySnippet,
      },
    });
    expect(body).toContain('role="tablist"');
    expect(body).toContain('data-testid="inspector-tab-operation"');
    expect(body).toContain('data-testid="inspector-tab-whole-file"');
    expect(body).toContain('data-testid="inspector-tab-proposals"');
    expect(body).toContain("panel:whole-file");
    expect(body).toMatch(/data-testid="inspector-tab-whole-file"[^>]*|aria-selected="true"[^>]*data-testid="inspector-tab-whole-file"/);
  });

  it("falls back to the first tab when activeTab does not match any tab", () => {
    const tabs: InspectorDrawerTab[] = [
      { id: "operation", label: "Merge" },
      { id: "recovery", label: "Recovery" },
    ];
    const { body } = render(WorkspaceInspectorDrawer, {
      props: {
        open: true,
        tabs,
        activeTab: "nonexistent",
        children: bodySnippet,
      },
    });
    expect(body).toContain("panel:operation");
  });

  it("closes on Escape via window keydown handler without stealing default-prevented events", () => {
    expect(source).toContain('<svelte:window onkeydown={onWindowKeydown} />');
    expect(source).toContain("if (!open || event.defaultPrevented) return;");
    expect(source).toContain('if (event.key === "Escape")');
    expect(source).toContain("event.preventDefault();");
  });
});
