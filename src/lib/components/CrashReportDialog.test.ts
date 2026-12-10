import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { isDialogEscape } from "../keyboard/dialogEscape";

const source = readFileSync(new URL("./CrashReportDialog.svelte", import.meta.url), "utf8");

describe("CrashReportDialog modal keyboard and focus safety", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "CrashReportDialog.svelte" });
    expect(warnings).toEqual([]);
  });

  it("sets aria-modal, tabindex, and focus trapping", () => {
    expect(source).toContain('role="dialog"');
    expect(source).toContain('aria-modal="true"');
    expect(source).toContain('tabindex="-1"');
    expect(source).toContain("use:trapFocus");
    expect(source).toContain('data-testid="crash-report-dialog"');
  });

  it("uses isDialogEscape guarded by !busy and leaves IME Escape alone", () => {
    expect(source).toContain('import { isDialogEscape } from "../keyboard/dialogEscape";');
    expect(source).toContain("if (busy || !isDialogEscape(event)) return;");
    expect(source).toContain("void resolve(false);");
    expect(isDialogEscape({ key: "Escape" })).toBe(true);
    expect(isDialogEscape({ key: "Escape", isComposing: true })).toBe(false);
    expect(isDialogEscape({ key: "Escape", keyCode: 229 })).toBe(false);
  });

  it("uses bg-black/50 scrim, pressedOnScrim drag guard, and fade/scale transitions", () => {
    expect(source).toContain("bg-black/50");
    expect(source).not.toContain("bg-black/40");
    expect(source).toContain("pressedOnScrim = event.target === event.currentTarget;");
    expect(source).toContain("const hit = pressedOnScrim && event.target === event.currentTarget;");
    expect(source).toContain("if (hit && !busy) void resolve(false);");
    expect(source).toContain("in:fade={backdropFade()}");
    expect(source).toContain("out:fade={backdropFadeOut()}");
    expect(source).toContain("in:scale={cardScale()}");
    expect(source).toContain("out:scale={cardScaleOut()}");
  });
});
