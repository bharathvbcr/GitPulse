import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");

describe("MaviNewThread compose dispatch hints", () => {
  it("compiles MaviNewThread and MaviPane without warnings", () => {
    for (const [name, source] of [
      ["MaviNewThread", newThreadSource],
      ["MaviPane", paneSource],
    ] as const) {
      const { warnings } = compile(source, { generate: "client", filename: `${name}.svelte` });
      expect(warnings.filter((w) => w.code !== "css-unused-selector"), name).toEqual([]);
    }
  });

  it("renders the prefilled target repository from dispatch hints", () => {
    const html = render(MaviNewThread, {
      props: {
        onStarted: () => {},
        prefill: "Implement feature",
        preferWorktree: true,
        initialRepoPath: "/work/secondary-repo",
        initialBaseBranch: "origin/main",
        initialBranchName: "mavi/implement-feature-ab12",
      },
    }).body;

    expect(html).toContain("secondary-repo");
    expect(html).toContain("Implement feature");
  });
});
