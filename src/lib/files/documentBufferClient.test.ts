import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const codeViewerSource = readFileSync(
  new URL("../components/files/CodeViewer.svelte", import.meta.url),
  "utf8",
);

describe("CodeViewer DocumentBufferService & edit-mode contracts", () => {
  it("decouples read-only splitFile from live editDraft typing", () => {
    const splitStart = codeViewerSource.indexOf("let splitFile = $derived.by(() => {");
    expect(splitStart).toBeGreaterThan(-1);
    const splitEnd = codeViewerSource.indexOf("});", splitStart);
    const splitBlock = codeViewerSource.slice(splitStart, splitEnd);
    expect(splitBlock).toContain("const text = content;");
    expect(splitBlock).not.toContain("editDraft");
    expect(splitBlock).not.toContain("isEditing");
  });

  it("wires DocumentBufferService commands for viewport lines, search, and handle cleanup", () => {
    expect(codeViewerSource).toContain("openDocumentBuffer");
    expect(codeViewerSource).toContain("getDocumentLines");
    expect(codeViewerSource).toContain("searchDocumentBuffer");
    expect(codeViewerSource).toContain("closeDocumentBuffer");
    expect(codeViewerSource).toContain("MAX_INLINE_EDIT_BYTES");
    expect(codeViewerSource).toContain("onWindowChange={handleDocWindowChange}");
  });
});
