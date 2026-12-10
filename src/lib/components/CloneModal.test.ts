import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import CloneModal from "./CloneModal.svelte";

const source = readFileSync(new URL("./CloneModal.svelte", import.meta.url), "utf8");

describe("CloneModal keyboard, focus, and accessibility safety", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "CloneModal.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders aria-modal, bg-black/50 scrim, and accessible directory picker label", () => {
    const { body } = render(CloneModal, { props: { isOpen: true } });
    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-modal="true"');
    expect(body).toContain("bg-black/50");
    expect(body).not.toContain("bg-black/40");
    expect(body).toContain('aria-label="Choose directory"');
  });

  it("uses isDialogEscape, focus trapping, and pressedOnScrim drag protection", () => {
    expect(source).toContain('import { isDialogEscape } from "../keyboard/dialogEscape";');
    expect(source).toContain("if (!isDialogEscape(event)) return;");
    expect(source).not.toContain('e.key === "Escape"');
    expect(source).toContain("use:trapFocus");
    expect(source).toContain("pressedOnScrim = event.target === event.currentTarget;");
    expect(source).toContain("const hit = pressedOnScrim && event.target === event.currentTarget;");
  });
});
