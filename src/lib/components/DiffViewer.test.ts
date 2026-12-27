// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { parseUnifiedDiff } from "../diff/wordDiff";
import { buildFilePatchForHunk } from "../diff/patchBuilder";
import { expandDiffLinesWithContext } from "./DiffViewer.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "DiffViewer.svelte"),
  "utf8"
);

/**
 * What the diff pane does is checked by rendering it: `harness/diff.html`
 * (`node scripts/browser-regressions.mjs --harness diff`) mounts the real
 * DiffViewer against fixture IPC and checks the busy state, staging (which
 * hunk or line each action sends, and what a truncated diff refuses), find,
 * change stepping, split pairing, wrapping and wrapped-row sizing, the empty
 * state, accessible names, that a refresh keeps the reader's place, each row's
 * language and the header icon, the gutter's width and pinning, the minimap, a
 * late impact answer being dropped, image blobs, and the preference seeding. `harness/uncommitted.html`
 * checks the file rail beside it. Only what a rendered page cannot see stays
 * here: invariants about cost.
 */
describe("DiffViewer source contracts", () => {
  it("reads image blobs without the content digest it never uses", () => {
    // Both sides go through one helper, so there is one read to check and no
    // side that could be added later without the flag.
    const reads = source.split('invoke<FileBlob>("cmd_get_file_blob", {').slice(1);
    expect(reads.length).toBe(1);
    // Each read's argument object ends at the first `});` after it opens.
    for (const read of reads) expect(read.slice(0, read.indexOf("});"))).toContain("withDigest: false");
    expect(source.split("readImageSide(").length - 1).toBe(4); // the definition, the two sides and a stash's untracked file
  });

  it("reads the two image sides separately, so one failing does not discard the other", () => {
    const load = source.slice(source.indexOf("async function loadImageBlobs"), source.indexOf("function retryImage"));
    expect(load).toContain("Promise.all");
    // The outer catch that nulled both sides is gone; a throw is caught per side.
    expect(load).not.toContain("catch");
    expect(source.slice(source.indexOf("async function readImageSide"), source.indexOf("async function loadImageBlobs"))).toContain("catch");
  });

  it("keeps the window key handler from taking another control's Enter and Escape", () => {
    // What a key does to a focused button is a rendered fact (harness/diff.html
    // dispatches it); these pin the structure that makes it true.
    const handler = source.slice(source.indexOf("function onWindowKeydown"), source.indexOf("Switches the diff to another commit"));
    expect(handler.slice(0, 400)).toContain("if (event.defaultPrevented) return;");
    // Enter that is not in the find box belongs to a control unless it is on the diff body.
    expect(handler).not.toMatch(/searchOpen && !typing && event\.key === "Enter"/);
    expect(handler).toContain("!onControl");
    // The find box owns its Enter and Escape: the shared in-place field
    // handles them on its own input and marks them handled, so the window
    // rule above (which returns on defaultPrevented) never sees them.
    expect(source).toContain("<FindField");
    const field = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "FindField.svelte"), "utf8");
    const keys = field.slice(field.indexOf("function onkeydown"), field.indexOf("</script>"));
    expect(keys).toContain('event.key === "Enter"');
    expect(keys).toContain('event.key === "Escape"');
    expect((keys.match(/event\.preventDefault\(\)/g) ?? []).length).toBe(2);
    expect(field).toMatch(/<input[\s\S]*?\{onkeydown\}/);
  });

  it("says a copied patch is partial when the backend cut the diff", () => {
    const copy = source.slice(source.indexOf("async function copyPatch"), source.indexOf("let selectedGraphRow"));
    expect(copy).toContain("if (cutByBackend) toastStore.warning(");
    // A renderer cut does not shorten `selectedDiff`, so it must not rename the button.
    expect(source).toContain('cutByBackend ? "Copy partial patch" : "Copy patch"');
    expect(source).not.toContain('title="Copy the whole patch as unified diff text"');
  });

  it("turns hunk and line staging off in whitespace mode, from one derived flag", () => {
    expect(source).toContain("let stagingBlocked = $derived(truncatedSource || whitespaceView);");
    // Every staging control reads the one flag; none re-derives it from truncation alone.
    expect(source).not.toContain("disabled={truncatedSource}");
    expect(source.split("disabled={stagingBlocked}").length - 1).toBe(7); // four hunk buttons, three selection buttons
    // The functions refuse too, so no path but the buttons can send a -w patch.
    expect(source).toContain("if (stagingBlocked || !$repoStore.selectedFilePath) return;");
    expect(source).toContain("if (stagingBlocked || !discardableId || !patch) return;");
    expect(source).toContain("if (whitespaceView || !lineSelectable(index)) return;");
  });

  it("words a failed read through describeFailure and offers Try again, not a spinner or a raw message", () => {
    // A read that failed is "couldn't determine" (the unknown tone), never a
    // blank pane or a pass. The headline is the shared template; the backend's
    // text is only the detail.
    expect(source).toContain('describeFailure({ verb: "read", object: "this diff" }, diffError)');
    expect(source).toContain('data-tone="unknown" role="alert"');
    expect(source).not.toContain("Could not read this diff");
    expect(source).not.toContain("animate-spin");
    expect(source.split(">Try again</button>").length - 1).toBe(2); // the diff read and the file list
    // The commit-history entry from d27e808e stays on the toolbar.
    expect(source).toContain("data-diff-history-toggle");
  });

  it("compiles", () => {
    const { warnings } = compile(source, { generate: "client", filename: "DiffViewer.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("parses through one reference-identity cache and composes each line's spans once", () => {
    // A scroll frame must not re-parse the diff or re-tokenize a visible line;
    // a render check sees the same rows either way and cannot tell.
    expect(source).toContain("const parseCache = createParseCache();");
    expect(source).not.toContain("parseUnifiedDiff($repoStore.selectedDiff || \"\")");
    expect(source).toContain("const spanCache = new WeakMap<");
  });

  it("keeps the codeintel query effects off the whole repo store", () => {
    // `$repoStore.x` inside an effect subscribes to the whole store, which
    // publishes a fresh object per keystroke and per status poll, so the
    // impact and head queries would be cancelled and re-sent on every one.
    for (const marker of [
      "getImpactAtRung(repoPath, filePath",
      'invoke<string>("cmd_get_head_id"',
      "getImpactLayeredMany(repo, kept",
    ]) {
      const at = source.indexOf(marker);
      expect(at, `${marker} is no longer in the component`).toBeGreaterThan(-1);
      const start = source.lastIndexOf("$effect(() => {", at);
      const end = source.indexOf("\n  });\n", at);
      expect(start).toBeGreaterThan(-1);
      expect(source.slice(start, end), `the effect around ${marker} reads $repoStore`).not.toContain("$repoStore");
    }
  });

  it("holds a Viewed mark to the content it was made on", () => {
    expect(source).toContain("setViewed(viewedScopeKey, path, viewed, viewedContentIds.get(path))");
    expect(source).toContain("viewedFilesStore.reconcile(scope, ids)");
    // Half-read, or left from a commit when Code selected a file, the rows are
    // another selection's and would unview working-tree files.
    expect(source).toMatch(/currentCommitId === null && !pending && outline\.files\.every\(\(f\) => f\.path === currentFilePath\)\s*\? shownContentIds\(lines, outline\)/);
  });

  it("supports Viewed file toggle checkboxes and non-overlapping hunk context expansion", () => {
    expect(source).toContain('data-testid="diff-viewed-toggle"');
    expect(source).toContain('data-testid="diff-file-viewed-toggle"');
    expect(source).toContain('data-testid="diff-expand-above"');
    expect(source).toContain('data-testid="diff-expand-below"');

    const raw = [
      "diff --git a/a.ts b/a.ts",
      "--- a/a.ts",
      "+++ b/a.ts",
      "@@ -4,2 +4,2 @@ function demo()",
      " line4",
      "+line5",
      "@@ -9,1 +10,1 @@",
      " line9",
    ].join("\n");
    const base = parseUnifiedDiff(raw);
    const fileLines = new Map<string, readonly string[]>([
      [
        "a.ts",
        ["line1", "line2", "line3", "line4", "line5", "line6", "line7", "line8", "line9", "line10", "line11"],
      ],
    ]);
    const expanded = expandDiffLinesWithContext(
      base,
      "a.ts",
      fileLines,
      new Map([
        ["a.ts\u00000", 2],
        ["a.ts\u00001", 10], // should clamp strictly to gap after line5 (lines 6..9)
      ]),
      new Map([["a.ts\u00001", 5]]),
    );
    const newNos = expanded.lines.filter((l) => l.newNo !== undefined).map((l) => l.newNo);
    expect(newNos).toEqual([2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);

    // Verify rewritten @@ header counts match expanded hunk rows for Stage Hunk.
    const firstHdrIdx = expanded.lines.findIndex((l) => l.type === "hdr" && l.content.startsWith("@@"));
    const firstHdr = expanded.lines[firstHdrIdx];
    expect(firstHdr.content).toBe("@@ -2,4 +2,4 @@ function demo()");
    expect(expanded.hunkMetaByHeaderLine.get(firstHdr)?.canExpandAbove).toBe(1);

    const patch = buildFilePatchForHunk(expanded.lines, "a.ts", firstHdrIdx);
    expect(patch).not.toBeNull();
    expect(patch!.hunks).toHaveLength(2);
    expect(patch!.hunks[0]).toMatchObject({
      old_start: 2,
      old_lines: 4,
      new_start: 2,
      new_lines: 4,
      header: "@@ -2,4 +2,4 @@ function demo()",
    });
    expect(patch!.hunks[0].lines).toHaveLength(4);
    expect(patch!.hunks[1].lines.every((l) => !l.is_selected)).toBe(true);
  });

  it("wires DevMap inline Go-to-Definition (Cmd-click, F12, gd) and caller/callee pills", () => {
    expect(source).toContain("resolveSymbolDefinition");
    expect(source).toContain("handleDiffTokenClick");
    expect(source).toContain('data-testid="diff-symbol-pills"');
    expect(source).toContain('event.key === "F12"');
    expect(source).toContain("pendingDiffGdPrefix");
  });

  it("detects Git LFS pointers, renders metadata cards with inline Pull and Raw toggle, and routes LFS images through cmd_lfs_read_object_preview", () => {
    expect(source).toContain("detectLfsPointerDiff");
    expect(source).toContain('data-testid="diff-lfs-pointer-card"');
    expect(source).toContain('data-testid="diff-lfs-pull-btn"');
    expect(source).toContain('data-testid="diff-lfs-raw-toggle"');
    expect(source).toContain('invoke<LfsObjectPreview>("cmd_lfs_read_object_preview"');
    expect(source).toContain('"cmd_lfs_pull"');
    expect(source).toContain("REPO_TASK_PROGRESS_EVENT");
    expect(source).toContain("nextOperationId");
    expect(source).toContain("formatTransferBytes");
  });

  it("renders merge parent switcher, includes selectedCommitParentIndex in viewSelectionKey, and resolves image previousRev from selected parent", () => {
    expect(source).toContain('data-testid="diff-merge-parents"');
    expect(source).toContain("repoStore.setCommitParentIndex(parentNum)");
    expect(source).toContain("const selectedParentIndex = $derived($repoStore.selectedCommitParentIndex);");
    expect(source).toContain("const activeParentIndex = $derived(selectedParentIndex ?? 1);");
    // The commit-files fetch keys on the derived, not on a whole-store read.
    expect(source).toContain("const parentIndex: number | null = selectedParentIndex;");
    expect(source).toContain("...(parentIndex != null && parentIndex > 1 ? { parentIndex } : {})");
    expect(source).toContain("request.parentOid ??");
    expect(source).toContain("`${request.commitId}^${request.parentIndex}`");
  });
});

describe("DiffViewer file rail and selection read strictly-equal store fields", () => {
  const viewer = readFileSync(new URL("./DiffViewer.svelte", import.meta.url), "utf8");

  it("builds the rail, its position and the path key without a whole-store read", () => {
    // `changeSetPathsKey` sorts every rail entry; with `$repoStore.statuses`
    // inside `rail` it re-sorted on every commit-message keystroke.
    const rail = viewer.slice(viewer.indexOf("const rail = $derived("), viewer.indexOf("// --- History tab"));
    expect(rail).toContain("statuses: repoStatuses,");
    expect(rail).not.toMatch(/\$(repoStore|graphStore)\b/);
    expect(viewer).toContain("const repoStatuses = $derived($repoStore.statuses);");
    expect(viewer).toContain("const selectionKind = $derived($repoStore.selectionKind);");
  });

  it("resolves the merge row from the rows already read, not from the whole graph store", () => {
    const row = viewer.slice(viewer.indexOf("let selectedGraphRow = $derived.by("), viewer.indexOf("let emptyCopy"));
    expect(row).toContain("historyRows.find(");
    expect(row).not.toMatch(/\$(repoStore|graphStore)\b/);
  });
});
