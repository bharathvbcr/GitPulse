import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "SplitPreviewShell.svelte"), "utf8");

describe("SplitPreviewShell contracts", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("owns split-sash ARIA orientation, reveal TTL, file search control, and CodeViewer forwarding", () => {
    expect(source).toContain('aria-orientation="horizontal"');
    expect(source).toContain('aria-orientation="vertical"');
    expect(source).toContain("use:fileSearchControl={previewSearchController}");
    expect(source).toContain("REVEAL_TTL_MS");
    expect(source).toContain("RERENDER_DELAY_MS = 150");
    expect(source).toContain("<CodeViewer");
    expect(source.match(/\{revealTarget\}/g)?.length).toBe(2);
    expect(source.match(/\{onSendSelectionToAgent\}/g)?.length).toBe(2);
    expect(source.match(/\{draftContent\}/g)?.length).toBe(2);
    expect(source.match(/\{onSave\}/g)?.length).toBe(2);
    expect(source.match(/\{onDraftChange\}/g)?.length).toBe(2);
    expect(source.match(/\{onRequestDiscard\}/g)?.length).toBe(2);
    expect(source.match(/\{readOnly\}/g)?.length).toBe(2);
  });
});
