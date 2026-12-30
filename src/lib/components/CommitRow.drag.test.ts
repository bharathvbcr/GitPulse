// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CommitRow from "./CommitRow.svelte";
import type { VisualCommitRow } from "../canvas/GraphRenderer";
import type { RefItem } from "../graph/graphDecorations";

const here = dirname(fileURLToPath(import.meta.url));
const rowSource = readFileSync(join(here, "CommitRow.svelte"), "utf8");
const tableSource = readFileSync(join(here, "CommitTable.svelte"), "utf8");

function makeRow(overrides: Partial<VisualCommitRow> = {}): VisualCommitRow {
  return {
    id: "abcdef1234567890abcdef1234567890abcdef12",
    parent_ids: [],
    summary: "feat: graph drag test",
    author_name: "Ada",
    author_email: "ada@example.com",
    timestamp: 1_700_000_000,
    lane: 0,
    color_index: 0,
    active_lanes: [0],
    active_lane_colors: [0],
    connections: [],
    is_merge: false,
    is_root: true,
    is_mainline: true,
    ...overrides,
  };
}

describe("CommitRow drag-and-drop and keyboard pick-and-drop", () => {
  it("marks non-supernode rows draggable and supernode rows non-draggable", () => {
    const normal = render(CommitRow, { props: { row: makeRow() } }).body;
    expect(normal).toContain('draggable="true"');
    expect(normal).toContain('data-commit-id="abcdef1234567890abcdef1234567890abcdef12"');

    const supernode = render(CommitRow, {
      props: {
        row: makeRow({
          supernode: {
            kind: "linear_run",
            commit_count: 5,
            head_commit_id: "1111111",
            tail_commit_id: "2222222",
            commit_ids: ["1111111", "2222222"],
          },
        }),
      },
    }).body;
    expect(supernode).toContain('draggable="false"');
  });

  it("renders valid branch chips as draggable, focusable drop targets while excluding head, tag, and other refs", () => {
    const refs: RefItem[] = [
      { name: "HEAD", kind: "head" },
      { name: "main", kind: "current-branch" },
      { name: "feature", kind: "local-branch" },
      { name: "origin/main", kind: "remote-branch" },
      { name: "v1.0.0", kind: "tag" },
      { name: "notes/commits", kind: "other" },
    ];
    const { body } = render(CommitRow, { props: { row: makeRow(), refs } });

    expect(body).toContain('data-branch-chip="main"');
    expect(body).toContain('data-branch-kind="current-branch"');
    expect(body).toContain('data-branch-chip="feature"');
    expect(body).toContain('data-branch-kind="local-branch"');
    expect(body).toContain('data-branch-chip="origin/main"');
    expect(body).toContain('data-branch-kind="remote-branch"');

    expect(body).not.toContain('data-branch-chip="HEAD"');
    expect(body).not.toContain('data-branch-chip="v1.0.0"');
    expect(body).not.toContain('data-branch-chip="notes/commits"');
  });

  it("wires HTML5 drag/drop handlers and keyboard pick/drop/cancel handlers without executing Git mutations directly", () => {
    expect(rowSource).toContain("ondragstart={handleCommitDragStart}");
    expect(rowSource).toContain("ondragend={handleDragEnd}");
    expect(rowSource).toContain("ondragover={(e) => handleBranchDragOver(e, r)}");
    expect(rowSource).toContain("ondragleave={(e) => handleBranchDragLeave(e, r)}");
    expect(rowSource).toContain("ondrop={(e) => handleBranchDrop(e, r)}");
    expect(rowSource).toContain("onkeydown={(e) => handleBranchKeydown(e, r)}");
    expect(rowSource).toContain("graphDragState.startKeyboardPick");
    expect(rowSource).toContain('graphDragState.cancel("escape")');

    // Never invoke repoStore.mergeBranch, rebaseInteractive, or cherryPick in drop handlers.
    expect(rowSource).not.toContain("repoStore.mergeBranch");
    expect(rowSource).not.toContain("repoStore.rebaseInteractive");
    expect(tableSource).not.toContain("repoStore.mergeBranch");
    expect(tableSource).not.toContain("repoStore.rebaseInteractive");
    expect(tableSource).not.toContain("repoStore.cherryPick");
  });

  it("wires CommitTable drop chooser, MergeBranchDialog, gitpulse:rebase, live region, and blur/repo-switch cleanup", () => {
    expect(tableSource).toContain('data-testid="graph-drop-chooser"');
    expect(tableSource).toContain('data-testid="graph-drop-merge"');
    expect(tableSource).toContain('data-testid="graph-drop-rebase"');
    expect(tableSource).toContain('data-testid="graph-drag-live-region"');
    expect(tableSource).toContain("loadMergeBranchDialog");
    expect(tableSource).toContain('"gitpulse:rebase"');
    expect(tableSource).toContain('graphDragState.cancel("repo-switch")');
    expect(tableSource).toContain('graphDragState.cancel("blur")');
  });
});
