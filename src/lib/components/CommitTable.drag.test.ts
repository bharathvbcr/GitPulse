// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// What the wiring does is exercised in harness/graph-drag-drop.html, on the painted rows.
const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "CommitTable.svelte"), "utf8");

describe("CommitTable drag-and-drop and keyboard pick-and-drop", () => {
  it("wires drag, drop and pick handlers on the list the canvas rows sit under", () => {
    const list = source.slice(source.indexOf("bind:this={container}"), source.indexOf('role="listbox"'));
    expect(list).toContain('draggable="true"');
    expect(list).toContain("ondragstart={handleTableDragStart}");
    expect(list).toContain("ondragover={handleTableDragOver}");
    expect(list).toContain("ondragleave={handleTableDragLeave}");
    expect(list).toContain("ondrop={handleTableDrop}");
    expect(list).toContain("ondragend={handleTableDragEnd}");
    expect(source).toContain("if (handlePickKeydown(e))");
    expect(source).toContain("graphDragState.startKeyboardPick");
    expect(source).toContain('graphDragState.cancel("escape")');
  });

  it("never runs a Git mutation from the table itself", () => {
    expect(source).not.toContain("repoStore.mergeBranch");
    expect(source).not.toContain("repoStore.rebaseInteractive");
    expect(source).not.toContain("repoStore.cherryPick");
  });

  it("wires the drop chooser, merge dialog, rebase event, live region, and blur/repo-switch cleanup", () => {
    expect(source).toContain('data-testid="graph-drop-chooser"');
    expect(source).toContain('data-testid="graph-drop-merge"');
    expect(source).toContain('data-testid="graph-drop-rebase"');
    expect(source).toContain('data-testid="graph-drag-live-region"');
    expect(source).toContain("loadMergeBranchDialog");
    expect(source).toContain('"gitpulse:rebase"');
    expect(source).toContain('graphDragState.cancel("repo-switch")');
    expect(source).toContain('graphDragState.cancel("blur")');
  });
});
