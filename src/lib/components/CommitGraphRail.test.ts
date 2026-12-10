import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const source = readFileSync(new URL("./CommitGraphRail.svelte", import.meta.url), "utf8");

describe("CommitGraphRail store selector isolation", () => {
  it("isolates graphStore.refs and repoStore.tags before calling buildRefsByCommit", () => {
    const rowsIdx = source.indexOf("const rows = $derived($graphStore.rows);");
    const graphRefsIdx = source.indexOf("const graphRefs = $derived($graphStore.refs);");
    const repoTagsIdx = source.indexOf("const repoTags = $derived($repoStore.tags);");
    const refsByCommitIdx = source.indexOf(
      "const refsByCommit = $derived(buildRefsByCommit(graphRefs, repoTags));",
    );

    expect(rowsIdx).toBeGreaterThan(-1);
    expect(graphRefsIdx).toBeGreaterThan(rowsIdx);
    expect(repoTagsIdx).toBeGreaterThan(rowsIdx);
    expect(refsByCommitIdx).toBeGreaterThan(graphRefsIdx);
    expect(refsByCommitIdx).toBeGreaterThan(repoTagsIdx);

    expect(source).not.toContain("buildRefsByCommit($graphStore.refs");
    expect(source).not.toContain("buildRefsByCommit(graphRefs, $repoStore.tags)");
    expect(source).not.toContain("buildRefsByCommit($graphStore.refs, $repoStore.tags)");
  });
});
