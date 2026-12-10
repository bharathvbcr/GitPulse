import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "svelte/compiler";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const read = (...parts: string[]) => readFileSync(join(here, ...parts), "utf8");

describe("Mavi embedded DiffViewer workspace contracts", () => {
  const embeddedReviewSource = read("MaviEmbeddedReview.svelte");
  const maviChangesSource = read("MaviChanges.svelte");
  const maviViewSource = read("MaviView.svelte");
  const diffViewerSource = read("..", "DiffViewer.svelte");

  it("compiles MaviEmbeddedReview, MaviChanges, and MaviView without compiler warnings", () => {
    for (const [name, source] of [
      ["MaviEmbeddedReview.svelte", embeddedReviewSource],
      ["MaviChanges.svelte", maviChangesSource],
      ["MaviView.svelte", maviViewSource],
    ] as const) {
      const { warnings } = compile(source, { generate: "client", filename: name });
      expect(
        warnings.filter((w) => w.code !== "css-unused-selector"),
        `${name} compiler warnings`,
      ).toEqual([]);
    }
  });

  it("wires DiffViewer with explicit repoPath, activeThreadKey, embedded mode, and direct maviStore.send dispatch", () => {
    expect(diffViewerSource).toContain("repoPath: propRepoPath = null");
    expect(diffViewerSource).toContain("activeThreadKey = null");
    expect(diffViewerSource).toContain("embedded = false");
    expect(diffViewerSource).toContain("resolveMaviThreadKeyForRepo");
    expect(diffViewerSource).toContain("await maviStore.send(matchedThreadKey, text)");
    expect(diffViewerSource).toContain('"cmd_stage_selective_patch"');
    expect(diffViewerSource).toContain('"cmd_unstage_selective_patch"');
    expect(diffViewerSource).toContain('"cmd_stage_file"');
    expect(diffViewerSource).toContain('"cmd_unstage_file"');
  });

  it("wires MaviEmbeddedReview with turn checkpoints, restore, staging, discard, and commit bound to root", () => {
    expect(embeddedReviewSource).toContain("<DiffViewer");
    expect(embeddedReviewSource).toContain("embedded={true}");
    expect(embeddedReviewSource).toContain("repoPath={root}");
    expect(embeddedReviewSource).toContain("activeThreadKey={threadKey}");
    expect(embeddedReviewSource).toContain("listTurnCheckpoints(root, 50)");
    expect(embeddedReviewSource).toContain("diffTurnCheckpoint(root, cp.id, against)");
    expect(embeddedReviewSource).toContain("restoreTurnCheckpoint(root, cp.ref_name");
    expect(embeddedReviewSource).toContain('"cmd_stage_file"');
    expect(embeddedReviewSource).toContain('"cmd_discard_changes"');
    expect(embeddedReviewSource).toContain('"cmd_commit"');
    expect(embeddedReviewSource).toContain('data-testid="mavi-turn-checkpoint-bar"');
    expect(embeddedReviewSource).toContain('data-testid="mavi-restore-turn-btn"');
    expect(embeddedReviewSource).toContain('data-testid="mavi-commit-discard-bar"');
    // Must never open a duplicate repository tab for isolated worktrees.
    expect(embeddedReviewSource).not.toContain("repoStore.openRepo");
  });

  it("opens on-disk files in embedded DiffViewer from MaviChanges without repoStore.openRepo and preserves MaviHunks for proposed edits", () => {
    expect(maviChangesSource).toContain("<MaviEmbeddedReview");
    expect(maviChangesSource).toContain("isPendingProposal");
    expect(maviChangesSource).toContain("<MaviHunks");
    const openInDiffBlock = maviChangesSource.slice(
      maviChangesSource.indexOf("function openInDiff"),
      maviChangesSource.indexOf("async function openChangeInEditor"),
    );
    expect(openInDiffBlock).not.toContain("openRepo");
    expect(openInDiffBlock).not.toContain("ensureChangeRepoOpen");
    expect(openInDiffBlock).toContain("expanded = true");
  });

  it("expands MaviView changes column cleanly while preserving multi-pane layout", () => {
    expect(maviViewSource).toContain("let reviewExpanded = $state(false);");
    expect(maviViewSource).toContain("mavi-changes-col-expanded");
    expect(maviViewSource).toContain("threadKey={record.key}");
    expect(maviViewSource).toContain("bind:expanded={reviewExpanded}");
  });
});
