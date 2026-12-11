import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { functionBody } from "../stores/sourceScan";

const source = readFileSync(new URL("./ReflogViewer.svelte", import.meta.url), "utf8");

describe("ReflogViewer interaction contract", () => {
  it("keeps the entry table inside a scrollable body", () => {
    const tableBranch = source.slice(
      source.indexOf("{:else if entries.length === 0}"),
      source.indexOf("</table>"),
    );

    expect(tableBranch).toContain('class="flex-1 min-h-0 overflow-auto"');
    expect(tableBranch).toContain('<thead class="sticky top-0');
  });

  it("provides a real action control without assigning interactive behavior to a table row", () => {
    const row = source.slice(
      source.indexOf("{#each shown as entry (entry.selector)}"),
      source.indexOf("{/each}", source.indexOf("{#each shown as entry (entry.selector)}")),
    );

    expect(row).toContain('<button\n                    type="button"');
    expect(row).toContain("aria-label={`Inspect ${entry.selector}");
    expect(row).toContain("onclick={() => inspectEntry(entry)}");
    expect(row).toContain("focus-visible:ring-accent");
    expect(row).not.toContain('tabindex="0"');
    expect(row).not.toContain("onkeydown=");
    expect(row).not.toContain('<tr\n                aria-label=');
  });

  it("leaves branch-here and reset-here to the details pane below", () => {
    // They lived on every row here and again in the graph's row menu. The
    // details pane sits under every Graph list and acts on whichever commit it
    // describes, through branches/commitActions.ts (tested there).
    expect(source).not.toContain("branchHere(");
    expect(source).not.toContain("resetHere(");
    expect(source).not.toContain("cmd_reset_preview");
    expect(source).not.toContain("repoStore.createBranch(");
    expect(source).not.toContain("repoStore.resetTo(");
    // The selector still reaches the prompts, as the label of the selection.
    expect(functionBody(source, "inspectEntry")).toContain("label: entry.selector");
    const details = readFileSync(new URL("./CommitDetails.svelte", import.meta.url), "utf8");
    expect(details).toContain("createBranchAt(selectedCommit.id, actionLabel)");
    expect(details).toContain("resetKeepTo(selectedCommit.id, actionLabel)");
    const row = readFileSync(new URL("./CommitRow.svelte", import.meta.url), "utf8");
    expect(row).toContain("await createBranchAt(row.id)");
    expect(row).toContain("await resetKeepTo(row.id)");
    expect(row).not.toContain("askText(");
  });

  it("reloads when HEAD moves in the same repository", () => {
    // A reset from the details pane (or a commit made in the terminal) adds an
    // entry; the list used to reload only on its own row actions.
    expect(source).toContain("const head = $graphStore.headId;");
    // Not on the graph's first head after a cold mount: that is a load, not a move.
    expect(source).toContain("if (prev && prev.repo === repo && prev.head && head && prev.head !== head) void load();");
  });

  it("discloses when the 200-entry request ceiling may hide older history", () => {
    expect(source).toContain("const REFLOG_ENTRY_LIMIT = 200;");
    expect(source).toContain("maxEntries: REFLOG_ENTRY_LIMIT");
    expect(source).toContain("entries.length >= REFLOG_ENTRY_LIMIT");
    expect(source).toContain("Showing the 200 most recent reflog entries");
    expect(source).toContain("Older reflog history may exist");
  });

  it("offers Agent ops snapshot listing and CAS undo review without auto-overwriting dirty worktrees", () => {
    expect(source).toContain('label: "Agent ops"');
    expect(source).toContain('invoke<OpSnapshotList>("cmd_list_op_snapshots"');
    expect(source).toContain('invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot"');
    expect(source).toContain("expected_refs: snap.refs.map((r) => ({");
    expect(source).toContain("expected_oid: r.current_oid");
    expect(source).toContain("expected_created_refs: (reviewPreview?.refs_to_delete ?? []).map((r) => ({");
    expect(source).toContain("confirm_dirty: confirmDirty");
    expect(source).toContain("<Checkbox");
    expect(source).toContain("checked={confirmDirty}");
    expect(source).toContain("onclick={confirmUndo}");
  });

  it("renders the unified two-column ReversibilityReviewPanel with deletion list and omission warnings", async () => {
    const reviewPanel = readFileSync(
      new URL("./ReversibilityReviewPanel.svelte", import.meta.url),
      "utf8",
    );
    expect(source).toContain("previewWorktreeSnapshot(repo, snap.op_ref)");
    expect(source).toContain("<ReversibilityReviewPanel");
    expect(source).toContain("Reversibility review · Snapshot #${reviewingOp.seq} (v${version})");
    expect(source).toContain("v2 snapshot");
    expect(source).toContain("undoSuccess = formatOpUndoSummary(outcome);");

    // Two-column layout: Reference impact + Worktree and snapshot impact
    expect(reviewPanel).toContain("grid grid-cols-1 lg:grid-cols-2");
    expect(reviewPanel).toContain("Reference impact");
    expect(reviewPanel).toContain("Refs to restore");
    expect(reviewPanel).toContain("Branches and tags to delete");
    expect(reviewPanel).toContain("will delete");
    expect(reviewPanel).toContain("Worktree and snapshot impact");
    expect(reviewPanel).toContain("Staged index:");
    expect(reviewPanel).toContain("Working tree:");
    expect(reviewPanel).toContain("Untracked files:");
    expect(reviewPanel).toContain("Partial snapshot omissions");
    expect(reviewPanel).toContain("remain untouched on disk");

    const { formatOpUndoSummary } = await import("../ops/model");
    expect(
      formatOpUndoSummary({
        seq: 14,
        op_ref: "refs/gitpulse/ops/14",
        restored_refs: 2,
        deleted_refs: 2,
        head_before: "aaaa1111",
        head_after: "bbbb2222",
        worktree_restored: true,
        safety_snapshot_ref: "refs/gitpulse/ops/15",
      }),
    ).toBe(
      "Restored 2 references, deleted 2 post-snapshot refs, restored worktree and staged index from snapshot #14. Safety snapshot saved at refs/gitpulse/ops/15.",
    );
  });
});
