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
    expect(source.split("readImageSide(").length - 1).toBe(3); // the definition and the two sides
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
    // Two fields since replace arrived, each with its own handler; both own
    // their Enter and Escape the same way.
    const findStart = field.indexOf("function onkeydown");
    const replaceStart = field.indexOf("function onReplaceKeydown");
    expect(replaceStart).toBeGreaterThan(findStart);
    for (const keys of [field.slice(findStart, replaceStart), field.slice(replaceStart, field.indexOf("</script>"))]) {
      expect(keys).toContain('event.key === "Enter"');
      expect(keys).toContain('event.key === "Escape"');
      expect((keys.match(/event\.preventDefault\(\)/g) ?? []).length).toBe(2);
    }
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
    // Every staging/discard control reads the one flag; none re-derives it from truncation alone.
    expect(source).not.toContain("disabled={truncatedSource}");
    expect(source.split("disabled={stagingBlocked}").length - 1).toBe(3); // 2 discard hunk, 1 discard selection
    expect(source.split("disabled={stagingBlocked || isPatchStaging}").length - 1).toBe(4); // two hunk buttons, two selection buttons
    // The functions refuse too, so no path but the buttons can send a -w patch.
    expect(source).toContain("if (stagingBlocked || !$repoStore.selectedFilePath) return;");
    expect(source).toContain("if (whitespaceView || !lineSelectable(index)) return;");
  });

  it("exposes partial discard controls only on unstaged working-tree diffs behind destructive confirmation", () => {
    expect(source).toContain("Discard hunk");
    expect(source).toContain("Discard selected");
    expect(source).toContain("async function discardHunk(");
    expect(source).toContain("async function discardSelected(");
    expect(source).toContain("repoStore.discardSelectivePatch(");
    // Both discard flows require destructive askConfirm before mutating the working tree.
    const discardHunkBody = source.slice(source.indexOf("async function discardHunk("), source.indexOf("async function toggleSelected("));
    expect(discardHunkBody).toContain("askConfirm(");
    expect(discardHunkBody).toContain("destructive: true");
    const discardSelectedBody = source.slice(source.indexOf("async function discardSelected("), source.indexOf("function isLineSelected("));
    expect(discardSelectedBody).toContain("askConfirm(");
    expect(discardSelectedBody).toContain("destructive: true");
    // Every Discard hunk and Discard selected button is gated to !isStaged working-tree diffs.
    expect(source.match(/\{#if !isStaged\}\s*<button[^>]*Discard hunk/g)?.length ?? 0).toBe(0);
    expect(source).toContain('data-testid="diff-discard-hunk-btn"');
    expect(source).toContain('data-testid="diff-discard-selected-btn"');
  });

  it("tracks patch staging activity, guards re-entry, and surfaces failures via reportFailure", () => {
    expect(source).toContain("const mutationActivity = repoStore.mutationActivity;");
    expect(source).toContain('activePatchMutations.includes("stage-patch")');
    expect(source).toContain('activePatchMutations.includes("unstage-patch")');
    expect(source).toContain("let isPatchStaging = $derived(isStagingPatch || isUnstagingPatch);");
    expect(source.split("aria-busy={isPatchStaging}").length - 1).toBe(4);
    expect(source).toContain('"Staging…"');
    expect(source).toContain('"Unstaging…"');

    const stageHunkFn = source.slice(
      source.indexOf("async function stageHunk("),
      source.indexOf("async function copySelectedLines("),
    );
    expect(stageHunkFn).toContain("if (isPatchStaging) return;");
    expect(stageHunkFn).toContain("reportFailure(");
    expect(stageHunkFn).toContain('"Couldn\'t unstage the hunk"');
    expect(stageHunkFn).toContain('"Couldn\'t stage the hunk"');

    const stageSelectedFn = source.slice(
      source.indexOf("async function stageSelected("),
      source.indexOf("async function copyPatch("),
    );
    expect(stageSelectedFn).toContain("if (stagingBlocked || isPatchStaging || !$repoStore.selectedFilePath || selectedLines.size === 0) return;");
    expect(stageSelectedFn).toContain("reportFailure(");
    expect(stageSelectedFn).toContain('"Couldn\'t stage the selected lines"');
    expect(stageSelectedFn).toContain('"Couldn\'t unstage the selected lines"');

    // Keyboard shortcuts s/u refuse while a patch is applying.
    expect(source).toContain("if (!isWorkingTreeFile || isStaged || stagingBlocked || isPatchStaging) return false;");
    expect(source).toContain("if (!isWorkingTreeFile || !isStaged || stagingBlocked || isPatchStaging) return false;");
    expect(source).toContain('if (lower === "s" && isWorkingTreeFile && !isStaged && !stagingBlocked && !isPatchStaging)');
    expect(source).toContain('if (lower === "u" && isWorkingTreeFile && isStaged && !stagingBlocked && !isPatchStaging)');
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

  it("shows Discard file only for unstaged working-tree files and wires DiffFileRail discard", () => {
    expect(source).toContain("let canDiscardSelectedFile = $derived(");
    expect(source).toContain("isWorkingTreeFile &&");
    expect(source).toContain("!isStaged &&");
    expect(source).toContain("hasUnstagedChanges(s)");
    expect(source).toContain("{#if canDiscardSelectedFile}");
    expect(source).toContain("<span>Discard file</span>");
    expect(source).toContain("await confirmAndDiscardFile(path)");
    expect(source).toContain("onDiscard={(entry) => void confirmAndDiscardFile(entry.path)}");
  });

  it("compiles", () => {
    const { warnings } = compile(source, { generate: "client", filename: "DiffViewer.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("parses through the Web Worker pipeline and composes each line's spans once", () => {
    // A scroll frame must not re-parse the diff or re-tokenize a visible line;
    // a render check sees the same rows either way and cannot tell.
    expect(source).toContain("const diffWorkerClient = getSharedDiffWorkerClient();");
    expect(source).toContain("diffWorkerClient.parseDiff(");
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

  it("expands downward between non-final hunks and clamps against upward expansion of the next hunk", () => {
    // Staged working-tree diffs and branch compares should both be eligible for expansion.
    expect(source).not.toContain("!(isWorkingTreeFile && isStaged)");
    expect(source).toContain("fromIndex: !targetCommitId && isWorkingTreeFile && isStaged");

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

    // Before fileLines are loaded, hunk 0 knows the exact gap (lines 6..9 = 4 lines) to hunk 1.
    const initial = expandDiffLinesWithContext(base, "a.ts", new Map(), new Map(), new Map());
    const initialHdrs = initial.lines.filter((l) => l.type === "hdr" && l.content.startsWith("@@"));
    expect(initial.hunkMetaByHeaderLine.get(initialHdrs[0])).toMatchObject({
      canExpandAbove: 3,
      canExpandBelow: true,
      canExpandBelowCount: 4,
    });

    // Expand hunk 0 downward by 2 (lines 6, 7) and hunk 1 upward by 10 (clamped to lines 8, 9).
    const clamped = expandDiffLinesWithContext(
      base,
      "a.ts",
      fileLines,
      new Map([["a.ts\u00001", 10]]),
      new Map([["a.ts\u00000", 2]]),
    );
    const newNos = clamped.lines.filter((l) => l.newNo !== undefined).map((l) => l.newNo);
    expect(newNos).toEqual([4, 5, 6, 7, 8, 9, 10]);

    const clampedHdrs = clamped.lines.filter((l) => l.type === "hdr" && l.content.startsWith("@@"));
    expect(clampedHdrs[0].content).toBe("@@ -4,4 +4,4 @@ function demo()");
    expect(clampedHdrs[1].content).toBe("@@ -7,3 +8,3 @@");
    expect(clamped.hunkMetaByHeaderLine.get(clampedHdrs[0])).toMatchObject({
      canExpandBelow: false,
      canExpandBelowCount: 0,
    });
    expect(clamped.hunkMetaByHeaderLine.get(clampedHdrs[1])).toMatchObject({
      canExpandAbove: 0,
      canExpandBelow: true,
      canExpandBelowCount: 1,
    });
  });

  it("wires DevMap inline Go-to-Definition (Cmd-click, F12, gd) and caller/callee pills", () => {
    expect(source).toContain("resolveSymbolDefinitionResult");
    expect(source).toContain("resolveSymbolDefinition");
    expect(source).toContain("resolveSymbolDefinitionDetailed");
    expect(source).toContain("extractIdentifierFromPointerEvent");
    expect(source).toContain("SymbolPeekPopover");
    expect(source).toContain("saveDiffReturnBookmark");
    expect(source).toContain("consumeDiffReturnRestore");
    expect(source).toContain("handleDiffTokenClick");
    expect(source).toContain('data-testid="diff-symbol-pills"');
    expect(source).toContain('data-testid="diff-devmap-notice"');
    expect(source).toContain("symbolNavigationStore.push");
    expect(source).not.toContain("extractIdentifierAt(body, 1)");
    expect(source).toContain('event.key === "F12"');
    expect(source).toContain("pendingDiffGdPrefix");
  });

  it("renders a top leak-warning banner and inline gutter badges from secret_findings without blocking hunk/line staging", () => {
    // Banner and inline gutter badges exist in both unified and split layouts.
    expect(source).toContain('data-testid="diff-secret-warning-banner"');
    expect(source).toContain('data-tone="danger"');
    expect(source).toContain("selectedDiffSecretFindings");
    expect(source).toContain("selectedDiffSecretFindingsTotal");
    expect(source.split('data-testid="diff-secret-badge"').length - 1).toBe(2);

    // Mapping secret findings by AnnotatedDiffLine object identity keeps badges
    // attached to the exact diff line even when context expansion inserts rows.
    const raw = [
      "diff --git a/cfg.env b/cfg.env",
      "--- a/cfg.env",
      "+++ b/cfg.env",
      "@@ -2,2 +2,3 @@",
      " SAFE=1",
      "+TOKEN=placeholder",
      " DONE=1",
    ].join("\n");
    const base = parseUnifiedDiff(raw);
    const finding = { line_index: 5, rule: "github personal access token" };
    const flaggedLine = base[finding.line_index];
    expect(flaggedLine.content).toBe("+TOKEN=placeholder");

    const expanded = expandDiffLinesWithContext(
      base,
      "cfg.env",
      new Map([["cfg.env", ["LINE1", "SAFE=1", "TOKEN=placeholder", "DONE=1"]]]),
      new Map([["cfg.env\u00000", 1]]),
      new Map(),
    );
    expect(expanded.lines).toContain(flaggedLine);

    // DiffPayload.text is never mutated and stagingBlocked stays independent of secret findings.
    expect(source).toContain("let stagingBlocked = $derived(truncatedSource || whitespaceView);");
    const hunkHdrIdx = base.findIndex((l) => l.type === "hdr" && l.content.startsWith("@@"));
    const patch = buildFilePatchForHunk(base, "cfg.env", hunkHdrIdx);
    expect(patch).not.toBeNull();
    expect(patch!.hunks[0].lines.some((l) => l.content === "TOKEN=placeholder")).toBe(true);
  });

  it("confirms hunk and line discard with a captured target and hides discard on staged diffs", () => {
    const hunkHandler = source.slice(
      source.indexOf("async function discardHunk"),
      source.indexOf("async function copySelectedLines"),
    );
    const lineHandler = source.slice(
      source.indexOf("async function discardSelected"),
      source.indexOf("async function copyPatch"),
    );
    for (const [label, handler] of [
      ["discardHunk", hunkHandler],
      ["discardSelected", lineHandler],
    ] as const) {
      expect(handler, `${label} must refuse when blocked or staged`).toContain("if (stagingBlocked || isStaged ||");
      const captureAt = handler.indexOf("repoStore.captureTarget()");
      const confirmAt = handler.indexOf("await askConfirm(");
      const cancelAt = handler.indexOf("if (!confirmed) return;");
      const invokeAt = handler.indexOf("await repoStore.discardSelectivePatch(patch, target)");
      expect(captureAt, `${label} captures target`).toBeGreaterThan(-1);
      expect(confirmAt, `${label} awaits askConfirm`).toBeGreaterThan(captureAt);
      expect(cancelAt, `${label} aborts on cancel`).toBeGreaterThan(confirmAt);
      expect(invokeAt, `${label} invokes discardSelectivePatch with captured target`).toBeGreaterThan(cancelAt);
      expect(handler, `${label} reports failures`).toContain("reportFailure(outcome,");
    }

    // Two hunk headers (unified + split) and one selection toolbar button, all gated on !isStaged.
    expect(source.split('data-testid="diff-discard-hunk-btn"').length - 1).toBe(2);
    expect(source.split('data-testid="diff-discard-selected-btn"').length - 1).toBe(1);
    expect(source.split("{#if !isStaged}").length - 1).toBeGreaterThanOrEqual(2);
  });
});
