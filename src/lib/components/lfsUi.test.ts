import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const ROOT = fileURLToPath(new URL("../../..", import.meta.url));

describe("DiffViewer and RepoPanel Git LFS UI wiring", () => {
  it("DiffViewer.svelte renders LFS pointer metadata card with inline preview and pull controls", () => {
    const source = readFileSync(
      path.join(ROOT, "src/lib/components/DiffViewer.svelte"),
      "utf8",
    );
    expect(source).toContain("extractLfsPointerDiff");
    expect(source).toContain("cmd_lfs_smudge_preview");
    expect(source).toContain("Git LFS pointer");
    expect(source).toContain("Pull object");
    expect(source).toContain("Show raw pointer");
  });

  it("RepoPanel.svelte includes Git LFS section with progress events and lock controls", () => {
    const source = readFileSync(
      path.join(ROOT, "src/lib/components/RepoPanel.svelte"),
      "utf8",
    );
    expect(source).toContain("Git LFS");
    expect(source).toContain("lfs-transfer-progress");
    expect(source).toContain("loadLfsStatus");
    expect(source).toContain("runLfsAction");
    expect(source).toContain("Unlock");
    expect(source).toContain("Track pattern");
  });
});
