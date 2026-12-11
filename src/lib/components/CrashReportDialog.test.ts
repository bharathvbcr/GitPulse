import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const source = readFileSync(new URL("./CrashReportDialog.svelte", import.meta.url), "utf8");

describe("CrashReportDialog keyboard accessibility", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "CrashReportDialog.svelte" });
    expect(warnings).toEqual([]);
  });

  it("focuses the title input on open through trapFocus instead of autofocus: false", () => {
    expect(source).not.toContain("autofocus: false");
    expect(source).toContain("bind:this={titleInputEl}");
    expect(source).toContain("use:trapFocus={{ initial: () => titleInputEl ?? null }}");
  });

  it("marks the dialog container with tabindex='-1' and handles Escape via isDialogEscape when not busy", () => {
    expect(source).toContain('import { isDialogEscape } from "../keyboard/dialogEscape"');
    expect(source).toContain('tabindex="-1"');
    expect(source).toContain("onkeydown={onDialogKeydown}");
    expect(source).toMatch(/if \(busy \|\| !isDialogEscape\(event\)\) return;/);
    expect(source).toContain("void resolve(false);");
  });
});
