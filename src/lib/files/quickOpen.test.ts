import { describe, expect, it } from "vitest";
import { rankQuickOpenFiles, scoreQuickOpenPath } from "./quickOpen";

describe("quickOpen ranking", () => {
  const files = [
    "src/lib/components/FileViewer.svelte",
    "src/lib/components/CommandPalette.svelte",
    "src/lib/files/editorGroupTree.ts",
    "src/lib/files/editorTabPersist.ts",
    "src-tauri/src/engine/content_search.rs",
    "src-tauri/src/engine/dcgrep.rs",
    "README.md",
  ];

  it("ranks open tabs first on empty query and on matching queries without a leading slash", () => {
    const openTabs = ["src-tauri/src/engine/dcgrep.rs", "README.md"];
    const empty = rankQuickOpenFiles(files, openTabs, "");
    expect(empty.slice(0, 2).map((item) => item.path)).toEqual(openTabs);
    expect(empty[0]?.isOpenTab).toBe(true);
    expect(empty[2]?.isOpenTab).toBe(false);

    const matching = rankQuickOpenFiles(files, ["src/lib/files/editorTabPersist.ts"], "editor");
    expect(matching[0]?.path).toBe("src/lib/files/editorTabPersist.ts");
    expect(matching[0]?.isOpenTab).toBe(true);
    expect(matching[1]?.path).toBe("src/lib/files/editorGroupTree.ts");
  });

  it("rewards filename and path-boundary fuzzy matches", () => {
    const ranked = rankQuickOpenFiles(files, [], "fv");
    expect(ranked[0]?.path).toBe("src/lib/components/FileViewer.svelte");

    const exact = scoreQuickOpenPath("src/lib/files/editorGroupTree.ts", "editorGroupTree.ts");
    const fuzzy = scoreQuickOpenPath("src/lib/files/editorGroupTree.ts", "egt");
    expect(exact).not.toBeNull();
    expect(fuzzy).not.toBeNull();
    expect(exact!.score).toBeGreaterThan(fuzzy!.score);
  });

  it("supports multi-token queries across directory and filename", () => {
    const ranked = rankQuickOpenFiles(files, [], "engine search");
    expect(ranked.map((r) => r.path)).toEqual(["src-tauri/src/engine/content_search.rs"]);
  });

  it("deduplicates open tabs that also appear in repoFiles", () => {
    const ranked = rankQuickOpenFiles(files, ["README.md"], "readme");
    expect(ranked).toHaveLength(1);
    expect(ranked[0]?.isOpenTab).toBe(true);
  });
});
