import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import WorkspaceImportModal from "./WorkspaceImportModal.svelte";

const source = readFileSync(new URL("./WorkspaceImportModal.svelte", import.meta.url), "utf8");

describe("WorkspaceImportModal modal keyboard and focus safety", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "WorkspaceImportModal.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders dialog attributes and bg-black/50 scrim when open", () => {
    const { body } = render(WorkspaceImportModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="workspace-import-modal"');
    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-modal="true"');
    expect(body).toContain('tabindex="-1"');
    expect(body).toContain("bg-black/50");
  });

  it("uses isDialogEscape, focus trapping, loading guard, and pressedOnScrim drag protection", () => {
    expect(source).toContain('import { isDialogEscape } from "../../keyboard/dialogEscape";');
    expect(source).toContain("use:trapFocus");
    expect(source).toContain("if (loading || !isDialogEscape(event)) return;");
    expect(source).toContain("pressedOnScrim = event.target === event.currentTarget;");
    expect(source).toContain("const hit = pressedOnScrim && event.target === event.currentTarget;");
  });
});
