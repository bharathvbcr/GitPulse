import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";

const source = readFileSync(new URL("./PulsePunchCard.svelte", import.meta.url), "utf8");

describe("PulsePunchCard component", () => {
  it("delegates bucketing to the tested metric", () => {
    expect(source).toContain("computePunchCard");
    expect(source).not.toContain("86400");
  });

  it("exposes the matrix to assistive tech as a grid", () => {
    expect(source).toContain('role="grid"');
    expect(source).toContain('role="row"');
    expect(source).toContain('role="columnheader"');
    expect(source).toContain('role="rowheader"');
    expect(source).toContain('role="gridcell"');
    expect(source).toContain("gridProps(");
    expect(source).toContain("gridRowProps(");
    expect(source).toContain("gridCellProps(");
    expect(source).toContain("nextGridCell(");
    expect(source).toContain("focusGridCell(");
    expect(source).toContain("cellAriaLabel(");
    expect(source).toContain("onfocus={");
    expect(source).toContain("onblur={");
    // Roving tabindex via gridCellProps — never 168 static tabindex="0" stops.
    expect(source).not.toContain('tabindex="0"');
  });

  it("renders an empty hour slot instead of collapsing it", () => {
    expect(source).toContain("{#if count > 0}");
    expect(source).toContain("{:else}");
  });

  it("states that the after-hours reading never leaves the machine", () => {
    expect(source).toContain("never leaves your machine");
  });
});
