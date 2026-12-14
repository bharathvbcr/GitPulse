import { describe, expect, it } from "vitest";
import { memoryStorage } from "../repos/persist";
import {
  folderToIncludeGlob,
  loadCustomSearchPresets,
  parseGlobList,
  saveCustomSearchPresets,
} from "./filterPresets";

describe("search filter presets", () => {
  it("parses comma and newline separated globs", () => {
    expect(parseGlobList("src-tauri/**/*.rs, src/**/*.ts\n  docs/*.md  ")).toEqual([
      "src-tauri/**/*.rs",
      "src/**/*.ts",
      "docs/*.md",
    ]);
    expect(parseGlobList("   ")).toEqual([]);
  });

  it("formats folder paths into recursive include globs", () => {
    expect(folderToIncludeGlob("src-tauri/src/engine")).toBe("src-tauri/src/engine/**");
    expect(folderToIncludeGlob("/src/lib/")).toBe("src/lib/**");
    expect(folderToIncludeGlob("")).toBe("");
  });

  it("persists and reloads custom presets while ignoring built-ins", () => {
    const storage = memoryStorage();
    expect(
      saveCustomSearchPresets(
        [
          { id: "b1", name: "Built in", include: "*.rs", exclude: "", builtIn: true },
          { id: "c1", name: "Backend only", include: "src-tauri/**/*.rs", exclude: "**/tests/**" },
        ],
        storage,
      ),
    ).toBe(true);
    expect(loadCustomSearchPresets(storage)).toEqual([
      { id: "c1", name: "Backend only", include: "src-tauri/**/*.rs", exclude: "**/tests/**" },
    ]);
  });
});
