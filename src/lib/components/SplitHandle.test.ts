import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import SplitHandle from "./SplitHandle.svelte";

const source = readFileSync(new URL("./SplitHandle.svelte", import.meta.url), "utf8");

describe("SplitHandle", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "SplitHandle.svelte" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("renders a vertical separator with always-visible 24px inline stepper buttons", () => {
    const { body } = render(SplitHandle, {
      props: {
        orientation: "vertical",
        label: "Resize sidebar",
        valuenow: 260,
        valuemin: 200,
        valuemax: 420,
        stepStartLabel: "Narrow sidebar",
        stepEndLabel: "Widen sidebar",
        canStepStart: true,
        canStepEnd: true,
        onStepStart: () => {},
        onStepEnd: () => {},
      },
    });
    expect(body).toContain('role="separator"');
    expect(body).toContain('aria-orientation="vertical"');
    expect(body).toContain('aria-label="Resize sidebar"');
    expect(body).toContain('aria-valuenow="260"');
    expect(body).toContain('aria-valuemin="200"');
    expect(body).toContain('aria-valuemax="420"');
    expect(body).toContain('tabindex="0"');
    expect(body).toContain('aria-label="Narrow sidebar"');
    expect(body).toContain('aria-label="Widen sidebar"');
    expect(body).toContain('data-split-step="start"');
    expect(body).toContain('data-split-step="end"');
    // Stepper buttons use gp-icon-btn data-size="sm" (24x24 WCAG 2.2 SC 2.5.8)
    // and tabindex="-1" so the separator stays the single keyboard Tab stop.
    expect(body).toContain('data-size="sm"');
    expect(body).toContain('tabindex="-1"');
  });

  it("renders a horizontal separator and disables stepper buttons at bounds", () => {
    const { body } = render(SplitHandle, {
      props: {
        orientation: "horizontal",
        label: "Resize the dock",
        valuenow: 160,
        valuemin: 160,
        valuemax: 600,
        stepStartLabel: "Make terminal dock taller",
        stepEndLabel: "Make terminal dock shorter",
        canStepStart: true,
        canStepEnd: false,
        onStepStart: () => {},
        onStepEnd: () => {},
      },
    });
    expect(body).toContain('role="separator"');
    expect(body).toContain('aria-orientation="horizontal"');
    expect(body).toContain('aria-label="Make terminal dock taller"');
    expect(body).toContain('aria-label="Make terminal dock shorter"');
    expect(body).toMatch(/data-split-step="end"[^>]*disabled/);
  });

  it("stops pointer and double-click propagation on inline stepper buttons", () => {
    expect(source).toContain("e.stopPropagation()");
    expect(source).toContain("onpointerdown={stop}");
    expect(source).toContain("ondblclick={stop}");
  });
});
