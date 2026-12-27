// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "MarkDevViewer.svelte"), "utf8");

describe("MarkDevViewer", () => {
  it("supports tri-mode viewing with rendered, split, and raw view options", () => {
    expect(source).toContain("viewMode");
    expect(source).toContain('"rendered"');
    expect(source).toContain('"split"');
    expect(source).toContain('"raw"');
  });

  it("integrates MarkDevLogo and brand header", () => {
    expect(source).toContain("MarkDevLogo");
    expect(source).toContain("MarkDev");
    expect(source).toContain(".MD");
  });

  it("calculates document reading stats and outline", () => {
    expect(source).toContain("calculateDocumentStats");
    // The outline is the renderer's own list of the ids it wrote, never a
    // second heading scan that can disagree with the page.
    expect(source).toContain("rendered.headings");
    expect(source).toContain("showOutline");
    expect(source).toContain("stats.wordCount");
    expect(source).toContain("stats.readingTimeMinutes");
  });

  it("renders markdown through renderMarkDevMarkdown and inserts it via MarkdownContent", () => {
    expect(source).toContain("renderMarkDevMarkdown(content, location, false, math)");
    expect(source).toContain("<MarkdownContent");
    expect(source).not.toContain("{@html");
  });

  it("embeds CodeViewer for raw and split modes with onSave support", () => {
    expect(source).toContain("<CodeViewer");
    expect(source).toContain("onSave");
    expect(source).toContain("draftContent");
    expect(source).toContain("onDraftChange");
    expect(source).toContain("onRequestDiscard");
    expect(source).toContain("dirty");
  });

  /**
   * This was the one call site that built `${repo}/${filePath}` with no
   * containment check at all, and swallowed the failure in a bare `catch {}`
   * — so its escape produced no diagnostics either. Rust proves containment
   * now, and the refusal has to reach the user.
   */
  it("provides an action to open in MarkDev desktop application", () => {
    expect(source).toContain("openInMarkDev");
    expect(source).toContain("openInDefaultApp");
    expect(source).toContain("Open in MarkDev");
    expect(source).not.toContain("@tauri-apps/plugin-opener");
    // The root and the relative path stay separate arguments — that is what
    // stops the webview naming an absolute path. (Asserting the absence of the
    // old `${repo}/${filePath}` literal would match the comment that explains
    // it, so the positive form is the honest check.)
    expect(source).toContain("openInDefaultApp(repo, filePath)");
    // A plain folder has no repository to prove containment in, editable or not.
    expect(source).toMatch(/\{#if !readOnly && !folderMode\}\s*<button\s+type="button"\s+onclick=\{openInMarkDev\}/);
    expect(source).toContain('repoStore.setError(describeError(err, "repo"))');
  });

  it("copies the source and reports a failed copy", () => {
    expect(source).toContain("handleCopySource");
    expect(source).toContain("if (!(await copyText(rawContent)))");
    expect(source).toContain(`repoStore.setError("Couldn't copy to clipboard")`);
  });

  it("never leaves the previous page up after a failed render", () => {
    expect(source).toContain("rendered = EMPTY_RENDER;");
    expect(source).toContain("renderError = formatError(err);");
  });

  it("re-renders and refetches backlinks only when the note itself changes, honouring repoPathOverride", () => {
    // repoStore publishes a fresh object per keystroke and per status poll.
    // `note` and the backlinks effect read a strictly-equal derived of the
    // repository path, so an unrelated publish rebuilds neither.
    expect(source).toContain("const repoPath = $derived(repoPathOverride ?? $currentRepoPath);");
    const noteAt = source.indexOf("let note = $derived");
    expect(noteAt).toBeGreaterThan(-1);
    expect(source.slice(noteAt, source.indexOf(");", noteAt))).not.toContain("$repoStore");
    const backlinksAt = source.indexOf("docsBacklinks(repo, path)");
    expect(backlinksAt).toBeGreaterThan(-1);
    const effect = source.slice(source.lastIndexOf("$effect(() => {", backlinksAt), backlinksAt);
    expect(effect).toContain("const repo = repoPath;");
    expect(effect).not.toContain("$repoStore");
  });

  it("switches rendered Markdown to raw when a split revealTarget names a line and forwards revealTarget + onSendSelectionToAgent to CodeViewer", () => {
    expect(source).toContain("revealTarget = null");
    expect(source).toContain("onSendSelectionToAgent");
    expect(source).toContain("revealTarget?.line !== null");
    expect(source.match(/\{revealTarget\}/g)?.length).toBe(2);
    expect(source.match(/\{onSendSelectionToAgent\}/g)?.length).toBe(2);
  });

  it("scrolls the rendered page inside the pane", () => {
    expect(source).toContain("min-h-0 min-w-0");
    expect(source).toContain("overflow-auto gp-scroll");
    expect(source).not.toContain("overflow-y-auto gp-scroll bg-background");
  });

  it("adapts split, outline, and toolbar density from measured container size instead of viewport breakpoints", () => {
    expect(source).toContain("resolveMarkDevLayout");
    expect(source).toContain("observeResize");
    expect(source).toContain("@container/markdev");
    expect(source).toContain("@container/md-preview");
    expect(source).not.toContain("md:block");
    expect(source).toContain("data-markdev-split={layout.splitDirection}");
    // One switcher, placed by the measured width: inline in the toolbar row,
    // or on its own row under it so a narrow pane never scrolls it away.
    expect(source.match(/\{@render modeSwitch\(\)\}/g)?.length).toBe(2);
    expect(source).toContain('{#if layout.toolbar === "inline"}');
    expect(source).toContain('{#if layout.toolbar === "stacked"}');
    expect(source).toContain("data-markdev-mode-row");
    expect(source).toContain("data-markdev-split-raw");
    expect(source).toContain("data-markdev-split-preview");

    const rawTag = source.slice(
      source.lastIndexOf("<div", source.indexOf("data-markdev-split-raw")),
      source.indexOf(">", source.indexOf("data-markdev-split-raw")) + 1,
    );
    // Stacked panes share the height and scroll themselves; side by side, each
    // keeps a minimum width and the row scrolls sideways.
    expect(rawTag).toContain("'w-full min-w-0 min-h-0'");
    expect(rawTag).toContain("min-w-[260px]");
    expect(rawTag).toContain("layout.splitDirection === 'vertical'");
    // Mutually exclusive min-* branches: static class before the split expression must not set min-h-0 or min-w-0.
    expect(rawTag.slice(rawTag.indexOf('class="'), rawTag.indexOf("{layout.splitDirection"))).not.toMatch(
      /\bmin-[hw]-0\b/,
    );

    const previewTag = source.slice(
      source.lastIndexOf("<div", source.indexOf("data-markdev-split-preview")),
      source.indexOf(">", source.indexOf("data-markdev-split-preview")) + 1,
    );
    expect(previewTag).toContain("'w-full min-w-0 min-h-0'");
    expect(previewTag).toContain("min-w-[260px]");
    // A stacked split must not be one scroller around both panes: every pane
    // scroller contains overscroll, so the wheel would never reach it.
    expect(source).toContain("? 'flex-col overflow-hidden'");
    expect(source).not.toContain("flex-col overflow-y-auto overflow-x-hidden");
    expect(previewTag.slice(previewTag.indexOf('class="'), previewTag.indexOf("{layout.splitDirection"))).not.toMatch(
      /\bmin-[hw]-0\b/,
    );
  });

  it("provides inline search and go-to-line in rendered markdown mode", () => {
    expect(source).toContain("import FindField from \"../FindField.svelte\"");
    expect(source).toContain("applyDomHighlights");
    expect(source).toContain("mdFindFieldRef");
    expect(source).toContain("handleMarkDevKeydown");
    expect(source).toContain("ongotoline={handleRenderedGoToLine}");
    expect(source).toContain('goToShortcut={shortcutTextLabel("⌘G", $hostPlatform.os)}');
  });

  /**
   * The backlinks were accent-coloured file names that did nothing when
   * clicked. They open through the route a link in the body takes, so a
   * backlink followed in a terminal pane opens in that pane too.
   */
  it("opens a backlink where a link in the note would open", () => {
    expect(source).toContain("backlinkNotice = openFileFromNote(note, { path: link.path, fragment: null }, onOpenLinkedFile);");
    expect(source).toContain("onclick={() => openBacklink(link)}");
    expect(source).not.toContain('<span class="font-mono text-accent">{link.path}</span>');
  });

  /**
   * One viewer instance shows every note its pane opens (nothing keys it by
   * file), so the scroller kept the previous note's offset and a note reached
   * by a link from the bottom of another opened in its middle.
   */
  it("starts a newly shown note at the top unless a link named a section", () => {
    const effect = source.slice(source.indexOf("let positionedFor"), source.indexOf("function scrollToHeading"));
    expect(effect).toContain('if (target) target.scrollIntoView({ block: "start" });');
    expect(effect).toContain("else if (positionedFor !== null && positionedFor !== arriving) previewContainerEl.scrollTo({ top: 0 });");
    expect(effect).toContain("positionedFor = arriving;");
  });

  /**
   * A search hit or a line link switches the page to Raw so the line can be
   * shown. The viewer is reused for the next note, and that one opened as
   * source too, although nobody had asked for Raw.
   */
  it("goes back to the page when Raw was for a line of another file, unless the reader chose Raw", () => {
    const effect = source.slice(source.indexOf("const wanted = revealIsFor("), source.indexOf("function chooseMode"));
    expect(effect).toContain("rawForLine = file;");
    expect(effect).toContain("if (rawForLine !== null && rawForLine !== file) {");
    expect(effect).toContain('if (viewMode === "raw") viewMode = "rendered";');
    const choose = source.slice(source.indexOf("function chooseMode"), source.indexOf("let showOutline"));
    expect(choose).toContain("rawForLine = null;");
    for (const mode of ["rendered", "split", "raw"]) {
      expect(source).toContain(`onclick={() => chooseMode("${mode}")}`);
    }
    expect(source).not.toMatch(/onclick=\{\(\) => \(viewMode = /);
  });

  /** Matched by path alone, a jump meant for the Code page flipped a terminal pane showing the same path. */
  it("answers only the line requests made for its own viewer, and names itself in its own", () => {
    expect(source).toContain("revealIsFor($revealRequest, file, revealScope)");
    expect(source).toContain("requestReveal(filePath, line, column ?? 1, undefined, revealScope);");
    expect(source.match(/\{revealScope\}/g)).toHaveLength(2);
    expect(source).not.toContain("$revealRequest?.path === filePath");
  });
});
