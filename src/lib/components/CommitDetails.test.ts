// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CommitDetails from "./CommitDetails.svelte";
import { deriveAiReadiness, describeAiTarget, type AiStatus } from "../stores/harnessStore";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "CommitDetails.svelte"),
  "utf8",
);

describe("CommitDetails", () => {
  it("renders empty state when no commit is selected", () => {
    const { body } = render(CommitDetails);
    expect(body).toBeDefined();
  });

  it("gates Explain on aiReadiness, so cloud-ready with no local server enables it", () => {
    // The gate is one derived value, not local discovery; the derivation itself
    // is covered in harnessStoreAiRoute.test.ts (vitest never runs $effect).
    expect(source).toContain("let aiReady = $derived($aiReadiness.ready);");
    expect(source).not.toContain("$harnessStore.ai?.ready");
    expect(source).not.toContain("$harnessStore.ai?.detail");
    expect(source).toContain("disabled={isExplaining || !aiReady || !currentCommitId}");
    expect(source).toContain("`Explain this commit with ${aiTarget}`");
    // Cloud ready, no local server answering: the readiness the button reads.
    const readiness = deriveAiReadiness({
      ai: {
        ready: false,
        detail: "No local model server answered.",
        selected: null,
        manvi: { state: "ready", mode: "cloud", model: "claude-sonnet-5-5", selection: { provider: "anthropic", model: "claude-sonnet-5-5" } },
      } as unknown as AiStatus,
      claudeCredential: { status: { keySaved: true, account: null, accountError: null, keyStoreAvailable: true, keyStoreError: null }, error: null },
    });
    expect(readiness.ready).toBe(true);
    expect(describeAiTarget(readiness)).toBe("claude-sonnet-5-5 (Claude API, via Manvi)");
  });

  it("has a resizable top edge: an accessible separator, no fixed h-64", () => {
    expect(source).not.toContain("h-64");
    expect(source).toContain('aria-label="Resize the commit details pane"');
    expect(source).toContain('role="separator"');
    expect(source).toContain("aria-valuemax={paneCeiling}");
    expect(source).toContain('title="Drag to resize · ↑/↓ to nudge"');
    expect(source).toContain("startPaneDrag(event, paneHeight, COMMIT_PANE_BOUNDS, {");
    expect(source).toContain("nudgedPaneHeight(event.key, paneHeight, COMMIT_PANE_RESIZE_STEP)");
  });

  it("sizes from the stored preference, capped by the column, and writes the store once per drag", () => {
    expect(source).toContain("dragHeight ?? $interfaceStore.commitPaneHeight");
    expect(source).toContain("COMMIT_PANE_MIN_VIEW_HEIGHT");
    expect(source).toContain("observeResize(parent,");
    const start = source.indexOf("function startResize(");
    const stop = source.indexOf("function handleResizeKey(");
    const drag = source.slice(start, stop);
    expect(drag.slice(drag.indexOf("onHeight:"), drag.indexOf("onEnd:"))).not.toContain("interfaceStore.");
    expect(drag).toContain("commitDragHeight();");
    expect(source).toContain("interfaceStore.setCommitPaneHeight(dragHeight)");
    expect(source).toContain("interfaceStore.setCommitPaneHeight(next)");
  });

  it("integrates LanguageLogo and formatPathParts for changed files", () => {
    expect(source).toContain("LanguageLogo");
    expect(source).toContain("formatPathParts");
    expect(source).toContain("filePath={f.path}");
  });

  it("labels the signature from the one-commit verification, not from the details", () => {
    expect(source).toContain("signatureLabel(details?.signature_check, details != null && details.signature_check === undefined)");
    expect(source).not.toContain("gpg_status");
    expect(source).not.toContain('"Unsigned"');
  });

  it("renders tag signature badges for tags on the selected commit and verifies on demand", () => {
    expect(source).toContain("const tagSignatures = repoStore.tagSignatures;");
    expect(source).toContain("const verifyingTags = repoStore.verifyingTags;");
    expect(source).toContain('data-testid="commit-tag-signature"');
    expect(source).toContain("signatureLabel(tagCheck, tagVerifying)");
    expect(source).toContain("repoStore.verifyTagSignature(tag.name)");
  });

  it("renders the cut-output notice and marks partial totals from the shared summary", () => {
    expect(source).toContain("summarizeCommitFiles(details)");
    expect(source).toContain('data-testid="commit-files-note"');
    expect(source).toContain('filesSummary.partial ? "+" : ""');
    expect(source).not.toContain("changedFileCount");
  });

  it("only announces clipboard success after the shared copy seam succeeds", () => {
    const shaCopy = source.slice(source.indexOf("async function copySha"), source.indexOf("async function copyMessage"));
    const messageCopy = source.slice(source.indexOf("async function copyMessage"), source.indexOf("async function explainCommit"));
    expect(shaCopy).toContain("if (!(await copyText(id)))");
    expect(messageCopy).toContain("if (!(await copyText(msg)))");
    expect(shaCopy).toContain("toastStore.error");
    expect(messageCopy).toContain("toastStore.error");
  });


  /**
   * The provenance effect tracked the whole repo store, so every draft
   * keystroke and status poll blanked the badge and re-issued the IPC for the
   * commit already on screen. It is keyed on repository + commit now, and only
   * a new key blanks the badge or outdates an in-flight request.
   */
  it("fetches provenance once per repository and commit, not per store publish", () => {
    // Keyed on the shared repository path and the derived commit id, both
    // compared by value: the effect itself runs only on a new target, so it
    // needs no hand-kept key in front of the fetch.
    const start = source.indexOf("$effect(() => {\n    const repo = $currentRepoPath;\n    const id = currentCommitId;");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, source.indexOf("// The label comes from the separate one-commit verification"));
    expect(effect).not.toContain("$repoStore");
    expect(source).not.toContain("provenanceKey");
    expect(effect.indexOf("++provenanceToken")).toBeLessThan(effect.indexOf("provenance = null"));
    expect(effect).toContain('"cmd_provenance_freshness"');
  });
});

describe("CommitDetails copy controls keyboard access", () => {
  it("shows the copy-message button on focus and gives both copy buttons accessible names", () => {
    const start = source.indexOf("onclick={() => copyMessage(headerSummary)}");
    expect(start).toBeGreaterThan(-1);
    const button = source.slice(start, source.indexOf("</button>", start));
    expect(button).toContain("group-focus-within/msg:opacity-100");
    expect(button).toContain("focus-visible:opacity-100");
    expect(button).toContain('aria-label="Copy commit message"');
    expect(source).toContain('aria-label="Copy commit SHA"');
    expect(source).toContain("group-hover/sha:opacity-100 group-focus-within/sha:opacity-100");
  });
});

describe("CommitDetails explain error scope", () => {
  it("clears a failed explanation when the commit or repository changes", () => {
    const start = source.indexOf("// A new commit or repository outdates an explanation");
    expect(start).toBeGreaterThan(-1);
    const untrackStart = source.indexOf("untrack(() => {", start);
    const block = source.slice(untrackStart, source.indexOf("});\n  });", untrackStart));
    expect(block).toContain("explainGuard?.cancel();");
    expect(block).toContain("explainFailure = null;");
  });

  it("holds the copied-flash timers and clears them when the pane unmounts", () => {
    expect(source).toContain("copiedShaTimer = setTimeout(");
    expect(source).toContain("copiedMessageTimer = setTimeout(");
    expect(source).toContain("clearTimeout(copiedShaTimer);");
    expect(source).toContain("clearTimeout(copiedMessageTimer);");
  });
});

describe("CommitDetails provenance detail strip", () => {
  it("renders actor_kind, session_id, attribution, and optional summary and transcript_path when provenance.session is present", () => {
    expect(source).toContain('data-testid="commit-provenance-strip"');
    expect(source).toContain('aria-label="Agent provenance"');
    expect(source).toContain("{#if provenance?.session}");
    expect(source).toContain("sess.actor_kind");
    expect(source).toContain("sess.session_id");
    expect(source).toContain("{sessionAttributionLabel(sess.attribution)}");
    expect(source).toContain("{#if sess.summary}");
    expect(source).toContain("{#if sess.transcript_path}");
  });
});

describe("CommitDetails single current commit", () => {
  it("takes its commit id from the same resolver as the commit list", () => {
    expect(source).toContain('import { resolveCurrentCommitId } from "../graph/currentCommit"');
    expect(source).toContain("let currentCommitId = $derived(\n    resolveCurrentCommitId(");
    expect(source).not.toContain("$repoStore.selectedCommitId || $graphStore.selectedCommit?.id");
  });

  it("never renders a zero file count for details that are not loaded", () => {
    expect(source).toContain('Changed files ({details ? filesSummary.count : "--"})');
    expect(source).not.toContain("Changed files ({filesSummary.count})");
  });

  it("tells a failed details read apart from an empty commit and offers Try again", () => {
    expect(source).toContain("{#if detailsFailure}");
    expect(source).toContain('detailsStatus === "error" ? describeFailure');
    expect(source).toContain('{ verb: "load", object: "commit details" }');
    expect(source).toContain("{failureLine(detailsFailure)}");
    expect(source).toContain("Try again</button>");
    expect(source).toContain("onclick={retryDetails}");
    // Retry re-reads the same selection; it must not drop a HEAD-moves or
    // Suspects pin (held by graphStore.offGraph.test.ts).
    expect(source).toContain("graphStore.retryDetails()");
  });

  it("orders the preview states: reading, failed, text, empty commit, no commit", () => {
    const start = source.indexOf("{#if diffLoading}");
    expect(start).toBeGreaterThan(-1);
    const preview = source.slice(start);
    const order = [
      "{#if diffLoading}",
      "{:else if diffFailure}",
      "{:else if previewLines.length > 0}",
      "{:else if currentCommitId !== null}",
      "{:else}",
    ].map((marker) => preview.indexOf(marker));
    expect(order.every((i) => i > -1)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    expect(preview).toContain("Reading the diff…");
    expect(preview).toContain("{failureLine(diffFailure)}");
    expect(source).toContain('{ verb: "read", object: "this diff" }');
    expect(source).toContain('{ verb: "explain", object: "this commit" }');
    expect(preview).toContain("No changes in this commit");
    expect(preview).toContain("No changes in this file");
    // "No commit selected" is reserved for having no commit at all.
    expect(preview.indexOf("No commit selected")).toBeGreaterThan(preview.indexOf("{:else if currentCommitId !== null}"));
    expect(source).toContain("$repoStore.selectedDiffPending");
    expect(source).toContain("repoStore.selectCommitFileDiff(id, filePath)");
    expect(source).toContain("repoStore.selectCommitDiff(id)");
  });

  it("derives the header commit from that id, never from a different commit", () => {
    const start = source.indexOf("let selectedCommit = $derived(");
    const block = source.slice(start, source.indexOf("let details = $state"));
    expect(block).toContain("currentCommitId === null");
    expect(block).toContain("graphSelectedCommit?.id === currentCommitId");
  });

  it("reads the store fields it keys on through strictly-equal deriveds declared before their readers", () => {
    // graphStore and repoStore publish a fresh object per emission; a bare
    // `$graphStore.rows` here re-walked every loaded row per keystroke.
    const fields = [
      "const repoSelectedId = $derived($repoStore.selectedCommitId);",
      "const graphSelectedCommit = $derived($graphStore.selectedCommit);",
      "const graphRows = $derived($graphStore.rows);",
      "const graphDetails = $derived($graphStore.selectedCommitDetails);",
    ];
    const resolver = source.indexOf("let currentCommitId = $derived(");
    for (const field of fields) {
      expect(source.indexOf(field), field).toBeGreaterThan(-1);
      expect(source.indexOf(field), field).toBeLessThan(resolver);
    }
    const block = source.slice(resolver, source.indexOf("let details = $state"));
    expect(block).not.toMatch(/\$(graphStore|repoStore)\b/);
  });

  it("mirrors the store's details without tracking the whole graph store, into raw state", () => {
    expect(source).toContain("let details = $state.raw<CommitDetailsPayload | null>(null);");
    const at = source.indexOf("const cached = graphDetails;");
    expect(at).toBeGreaterThan(-1);
    const effect = source.slice(source.lastIndexOf("$effect(() => {", at), source.indexOf("\n  });\n", at));
    expect(effect).not.toMatch(/\$(graphStore|repoStore|interfaceStore)\b/);
  });

  it("renders merge parent switcher only when details.parent_ids.length > 1 and wires setCommitParentIndex", () => {
    expect(source).toContain("readDetails.parent_ids.length > 1");
    expect(source).toContain('data-testid="commit-merge-parents"');
    expect(source).toContain("repoStore.setCommitParentIndex(parentNum)");
    expect(source).toContain("Diff against Parent ${parentNum} (${shortHash(parentId, 8)})");
  });
});

describe("CommitDetails file restore actions", () => {
  it("exposes restore at commit and restore before commit actions on changed-file rows", () => {
    expect(source).toContain("restoreFileFromCommitAction");
    expect(source).toContain('data-testid="restore-file-at-commit"');
    expect(source).toContain('title="Restore file at this commit"');
    expect(source).toContain('aria-label="Restore {f.path} at this commit"');
    expect(source).toContain("restoreFileFromCommitAction(currentCommitId, f.path, false)");
    expect(source).toContain('data-testid="restore-file-before-commit"');
    expect(source).toContain('title="Restore version before this commit"');
    expect(source).toContain('aria-label="Restore {f.path} before this commit"');
    expect(source).toContain("restoreFileFromCommitAction(currentCommitId, f.path, true)");
    expect(source).toContain('f.status_code !== "D"');
    expect(source).toContain("(details?.parent_ids?.length ?? 0) > 0");
  });
});
