// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import type {
  ConflictChunk,
  ConflictDocument,
  ConflictResolutionChoice,
} from "../diff/conflict";
import { render } from "svelte/server";
import ConflictEditor, {
  adoptResolutions,
  buildAutoResolveApplyRequest,
  buildProposalResolutionsPayload,
  canFinalizeConflictSave,
  clearCustomDraftsForDocument,
  conflictDraftKey,
  createInitialProposalFileState,
  describeProposedFile,
  proposalSeedText,
  proposalSeedUnavailable,
  restoreLineEndings,
  evaluateProposalFileResolution,
  flushCustomDrafts,
  hasConflictMarkers,
  keepProposalEdits,
  keptProposalEdits,
  materializeProposalDocument,
  MAX_PROPOSAL_CONTENT_BYTES,
  resolutionTierLabel,
  summarizeAutoResolveOutcome,
  type ConflictCustomDrafts,
  type ProposalFileEditState,
} from "./ConflictEditor.svelte";
import { unsavedEditorDrafts } from "../files/editorDraftRegistry";
import type {
  AutoResolveAllOutcome,
  ProposalSessionFile,
  ProposalSessionSnapshot,
} from "../diff/conflictSession";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "ConflictEditor.svelte"),
  "utf8",
);
const appCss = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "..", "app.css"), "utf8");

function openingTagContaining(tagName: string, marker: string): string {
  const markerIndex = source.indexOf(marker);
  expect(markerIndex, `missing ${marker}`).toBeGreaterThan(-1);
  const start = source.lastIndexOf(`<${tagName}`, markerIndex);
  const end = source.indexOf(">", markerIndex);
  expect(start, `missing <${tagName}> for ${marker}`).toBeGreaterThan(-1);
  expect(end, `unterminated <${tagName}> for ${marker}`).toBeGreaterThan(start);
  return source.slice(start, end + 1);
}

/**
 * The real wire types, not structural mirrors. The mirrors could not fail on
 * drift: they were assignable to whatever the component declared, so both
 * sides could go stale together.
 */
function chunk(index: number, resolution: ConflictResolutionChoice): ConflictChunk {
  return {
    chunk_index: index,
    start_line: index * 10,
    end_line: index * 10 + 3,
    ours_label: "HEAD",
    ours_content: `ours ${index}`,
    theirs_label: "feature",
    theirs_content: `theirs ${index}`,
    resolution,
    // Rust has always sent these; the structural mirror this file used to
    // declare simply left them out, and nothing could say so.
    ours_crlf: [],
    theirs_crlf: [],
    local_crlf: false,
  };
}

function doc(path: string, chunks: ConflictChunk[]): ConflictDocument {
  return {
    diagnostics: [],
    marker_size: 7,
    file_path: path,
    segments: chunks.map((Conflict) => ({ Conflict })),
    total_conflicts: chunks.length,
    crlf: false,
    trailing_newline: true,
    final_crlf: false,
    normal_crlf_flags: [],
  };
}

describe("adoptResolutions (stale-parse protection)", () => {
  it("does not apply an old choice to changed conflict content", () => {
    const current = doc("a.txt", [chunk(0, "AcceptOurs")]);
    const next = doc("a.txt", [chunk(0, "Unresolved")]);
    next.segments[0].Conflict!.theirs_content = "new incoming change";
    expect(adoptResolutions(next, current).segments[0].Conflict?.resolution).toBe("Unresolved");
  });

  it("does not carry choices when surrounding content or line endings change", () => {
    const current = doc("a.txt", [chunk(0, "AcceptTheirs")]);
    const next = doc("a.txt", [chunk(0, "Unresolved")]);
    next.trailing_newline = false;
    expect(adoptResolutions(next, current).segments[0].Conflict?.resolution).toBe("Unresolved");
  });
  it("carries choices onto a parse that now shows the common ancestor", () => {
    const current = doc("a.txt", [chunk(0, "AcceptOurs")]);
    const next = doc("a.txt", [chunk(0, "Unresolved")]);
    next.segments[0].Conflict!.stage_base = "before";
    expect(adoptResolutions(next, current).segments[0].Conflict).toMatchObject({ resolution: "AcceptOurs", stage_base: "before" });
  });
  it("carries same-file resolutions onto a fresh parse by chunk index", () => {
    const current = doc("a.txt", [chunk(0, "Unresolved"), chunk(1, "AcceptTheirs"), chunk(2, { Custom: "merged line" })]);
    const next = doc("a.txt", [chunk(0, "Unresolved"), chunk(1, "Unresolved"), chunk(2, "Unresolved")]);
    const merged = adoptResolutions(next, current);
    expect(merged.segments.map((seg) => seg.Conflict?.resolution)).toEqual([
      "Unresolved",
      "AcceptTheirs",
      { Custom: "merged line" },
    ]);
  });

  it("leaves a different file's parse untouched", () => {
    const current = doc("a.txt", [chunk(0, "AcceptOurs")]);
    const next = doc("b.txt", [chunk(0, "Unresolved")]);
    expect(adoptResolutions(next, current).segments[0].Conflict?.resolution).toBe("Unresolved");
  });

  it("returns the next parse unchanged when nothing was resolved yet", () => {
    const current = doc("a.txt", [chunk(0, "Unresolved")]);
    const next = doc("a.txt", [chunk(0, "AcceptOurs")]);
    expect(adoptResolutions(next, current).segments[0].Conflict?.resolution).toBe("AcceptOurs");
  });

  it("handles a null current doc and leaves the previous doc unmutated", () => {
    const next = doc("a.txt", [chunk(0, "AcceptTheirs")]);
    expect(adoptResolutions(next, null)).toBe(next);
    const current = doc("a.txt", [chunk(0, "AcceptOurs")]);
    adoptResolutions(next, current);
    expect(current.segments[0].Conflict?.resolution).toBe("AcceptOurs");
  });
});

describe("common ancestor", () => {
  it("shows the one in the file's markers, and else the one from the index", () => {
    expect(source).toContain("{@const ancestor = chunk.base_content ?? chunk.stage_base}");
    expect(source).toContain('{#if ancestor !== undefined && ancestor !== null}<details class="base-context"><summary>Common ancestor</summary>');
  });
});

describe("ConflictEditor load-effect memo guard", () => {
  it("reloads only when the conflicted file or repo actually changes", () => {
    // repoStore republishes fresh objects every ~6s status poll; reloading
    // per emission would churn IPC and replace parsedDoc mid-edit.
    // The load effect depends only on the repository key, the conflicted file
    // and Retry, each compared by value, and runs the load untracked.
    const start = source.indexOf("$effect(() => {\n    const repo = $currentRepoPath;\n    const file = selectedFile;");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, source.indexOf("function loadConflict", start));
    expect(effect).toContain("void retryRevision;");
    expect(effect).toContain("untrack(() => loadConflict(repo, file));");
    expect(source).not.toContain("loadedKey");
  });

  it("does not cancel an in-flight load via effect teardown on memo hits", () => {
    // Svelte runs an effect's previous teardown before EVERY re-run, so the
    // load guard must be cancelled explicitly in the body instead.
    const loadIdx = source.indexOf("const guard = createAsyncGuard();");
    const explicitCancel = source.indexOf("loadGuard?.cancel();", source.indexOf("let loadedKey"));
    expect(explicitCancel).toBeGreaterThan(-1);
    expect(explicitCancel).toBeLessThan(loadIdx);
    expect(source.match(/return \(\) => \{\s*guard\.cancel\(\);\s*\};/g)).toBeNull();
  });

  it("routes landed snapshots through persistent recovery and waits for accepted saves", () => {
    expect(source).toContain("const next = conflictSessions.open(repo, snapshot);");
    expect(source).toContain("parsedDoc = materializeResolution(next);");
    expect(source).toContain("await editorFileSaveQueue.whenIdle(fileSaveKey(repo, file));");
  });
});

describe("ConflictEditor wholesale-replaced state", () => {
  it("keeps the session draft and staged review diff out of deep proxies", () => {
    // Each is a fresh object (a defensive copy from conflictSessions, an IPC
    // answer) and is only ever reassigned, so proxying it is pure overhead.
    expect(source).toContain("let draft = $state.raw<ConflictDraft | null>(null);");
    expect(source).toContain("let reviewDiff = $state.raw<DiffPayload | null>(null);");
    // Nothing writes into them in place, which raw state would not notice.
    expect(source).not.toMatch(/\bdraft\.[\w.]+\s*=[^=]/);
    expect(source).not.toMatch(/\bdraft\.(?:state|undo|redo|recovery)(?:\.\w+)*\.(?:push|pop|shift|splice|unshift)\(/);
    expect(source).not.toMatch(/\breviewDiff\.\w+\s*=[^=]/);
  });
});

describe("ConflictEditor journal completeness", () => {
  it("records the completed write before stale UI checks", () => {
    const body = source.slice(
      source.indexOf("async function saveResolved"),
      source.indexOf("</script>", source.indexOf("async function saveResolved")),
    );
    const write = body.indexOf('await invoke<Guarded<ConflictSaveOutcome>>("cmd_save_conflict"');
    const successJournal = body.indexOf("harnessStore.recordAction", write);
    const nextGuard = body.indexOf("if (!guard.isLive()", write);
    expect(write).toBeGreaterThan(-1);
    expect(successJournal).toBeGreaterThan(write);
    expect(successJournal).toBeLessThan(nextGuard);

    const caught = body.indexOf("} catch", nextGuard);
    const failureJournal = body.indexOf("harnessStore.recordAction", caught);
    const failureGuard = body.indexOf("if (guard.isLive()", caught);
    expect(failureJournal).toBeGreaterThan(caught);
    expect(failureJournal).toBeLessThan(failureGuard);
  });
});

describe("ConflictEditor custom draft lifecycle", () => {
  it.each(["", " ", "\n\t"])("preserves intentional blank custom content %j", (value) => {
    const document = doc("a.txt", [chunk(0, "Unresolved")]);
    flushCustomDrafts(document, "/repo", "a.txt", {
      [conflictDraftKey("/repo", "a.txt", 0)]: { value, active: true },
    });
    expect(document.segments[0].Conflict?.resolution).toEqual({ Custom: value });
  });
  it("keeps chunk-zero drafts isolated when switching between files", () => {
    const drafts: ConflictCustomDrafts = {
      [conflictDraftKey("/repo", "a.txt", 0)]: { value: "draft for a", active: true },
      [conflictDraftKey("/repo", "b.txt", 0)]: { value: "draft for b", active: true },
    };
    const first = doc("a.txt", [chunk(0, "Unresolved")]);
    const second = doc("b.txt", [chunk(0, "Unresolved")]);

    flushCustomDrafts(first, "/repo", "a.txt", drafts);
    flushCustomDrafts(second, "/repo", "b.txt", drafts);

    expect(first.segments[0].Conflict?.resolution).toEqual({ Custom: "draft for a" });
    expect(second.segments[0].Conflict?.resolution).toEqual({ Custom: "draft for b" });
    expect(conflictDraftKey("/repo", "a.txt", 0)).not.toBe(
      conflictDraftKey("/repo", "b.txt", 0),
    );
    expect(source).toContain("const customTimers = new Map<string");
    expect(source).toContain("conflictDraftKey(next.repo, next.snapshot.file_path, Number(index))");
  });

  it("refuses to save while a newly selected file is still showing the prior parse", () => {
    const save = source.slice(
      source.indexOf("async function saveResolved"),
      source.indexOf("</script>", source.indexOf("async function saveResolved")),
    );
    expect(save).toContain("if (document && document.file_path !== file) return;");
    expect(source).toContain("document.file_path !== selectedFile");
  });

  it("flushes the latest custom value before an immediate save resolves the document", () => {
    const document = doc("a.txt", [chunk(0, { Custom: "previous value" })]);
    const drafts: ConflictCustomDrafts = {
      [conflictDraftKey("/repo", "a.txt", 0)]: { value: "latest keystroke", active: true },
    };

    flushCustomDrafts(document, "/repo", "a.txt", drafts);

    expect(document.segments[0].Conflict?.resolution).toEqual({ Custom: "latest keystroke" });
    const save = source.slice(
      source.indexOf("async function saveResolved"),
      source.indexOf("</script>", source.indexOf("async function saveResolved")),
    );
    expect(save.indexOf("flushCustomDrafts(")).toBeGreaterThan(-1);
    expect(save.indexOf("flushCustomDrafts(")).toBeLessThan(
      save.indexOf('invoke<Guarded<ConflictSaveOutcome>>("cmd_save_conflict"'),
    );
  });

  it("preserves drafts after a failed save and clears only the saved target", () => {
    const firstKey = conflictDraftKey("/repo", "a.txt", 0);
    const secondKey = conflictDraftKey("/repo", "b.txt", 0);
    const drafts: ConflictCustomDrafts = {
      [firstKey]: { value: "draft for a", active: true },
      [secondKey]: { value: "draft for b", active: true },
    };
    const first = doc("a.txt", [chunk(0, { Custom: "draft for a" })]);

    // Flush is the last synchronous draft operation before resolve/write. If
    // either backend call fails, the component takes its catch path without
    // invoking the success-only clearing helper.
    flushCustomDrafts(first, "/repo", "a.txt", drafts);
    expect(drafts[firstKey]).toEqual({ value: "draft for a", active: true });
    expect(drafts[secondKey]).toEqual({ value: "draft for b", active: true });

    clearCustomDraftsForDocument(drafts, "/repo", "a.txt", first);
    expect(drafts[firstKey]).toBeUndefined();
    expect(drafts[secondKey]).toEqual({ value: "draft for b", active: true });

    const save = source.slice(
      source.indexOf("async function saveResolved"),
      source.indexOf("</script>", source.indexOf("async function saveResolved")),
    );
    const write = save.indexOf('await invoke<Guarded<ConflictSaveOutcome>>("cmd_save_conflict"');
    const clear = save.indexOf("clearCustomDraftsForDocument(");
    const outerCatch = save.lastIndexOf("} catch (error)", save.indexOf("} finally"));
    expect(outerCatch).toBeGreaterThan(clear);
    const failedSave = save.slice(outerCatch, save.indexOf("} finally"));
    expect(clear).toBeGreaterThan(write);
    expect(failedSave).not.toContain("clearCustomDraftsForDocument(");
  });

  it("does not clear newer choices and sends write and stage through one native transaction", () => {
    expect(canFinalizeConflictSave(7, 7)).toBe(true);
    expect(canFinalizeConflictSave(7, 8)).toBe(false);

    const save = source.slice(
      source.indexOf("async function saveResolved"),
      source.indexOf("</script>", source.indexOf("async function saveResolved")),
    );
    const write = save.indexOf('await invoke<Guarded<ConflictSaveOutcome>>("cmd_save_conflict"');
    const superseded = save.indexOf("canFinalizeConflictSave(saveRevision, editRevision)");
    const clear = save.indexOf("clearCustomDraftsForDocument(");
    const stage = save.indexOf("await editorFileSaveQueue.run(");
    expect(superseded).toBeGreaterThan(write);
    expect(clear).toBeGreaterThan(superseded);
    expect(stage).toBeGreaterThan(-1);
    expect(save).not.toContain("repoStore.stageFile(");
    expect(save).toContain("request.revision, savedState");
    expect(save.slice(superseded, clear)).toContain("return");
  });

  it("locks every resolution mutator until writing and staging have both settled", () => {
    expect(openingTagContaining("select", "bind:value={selectedFile}"))
      .toContain("disabled={isSaving}");
    for (const label of [
      "Accept all current (ours)",
      "Accept all incoming (theirs)",
    ]) {
      expect(openingTagContaining("button", label), label).toContain("disabled={isSaving}");
    }
    expect(source).toContain("<ConflictComparison {chunk} disabled={isSaving}");
    const comparison = readFileSync(new URL("./ConflictComparison.svelte", import.meta.url), "utf8");
    expect(comparison).toContain("<button {disabled} aria-pressed={chunk.resolution === accept}");
    expect(comparison).toContain("<button {disabled} aria-pressed={chunk.resolution === both}");
    expect(openingTagContaining("textarea", "Type the exact content this conflict"))
      .toContain("disabled={isSaving}");

    const save = source.slice(
      source.indexOf("async function saveResolved"),
      source.indexOf("</script>", source.indexOf("async function saveResolved")),
    );
    expect(save.indexOf("isSaving = true")).toBeLessThan(
      save.indexOf('invoke<Guarded<ConflictSaveOutcome>>("cmd_save_conflict"'),
    );
    expect(save.indexOf("isSaving = false")).toBeGreaterThan(
      save.indexOf("await editorFileSaveQueue.run("),
    );
  });

  it("updates the document synchronously on input and only debounces preview work", () => {
    const input = source.slice(
      source.indexOf("function onCustomInput"),
      source.indexOf("async function updatePreview"),
    );
    expect(input.indexOf("setDocumentChunkResolution(")).toBeGreaterThan(-1);
    expect(input.indexOf("setDocumentChunkResolution(")).toBeLessThan(
      input.indexOf("setTimeout("),
    );
  });
});

describe("ConflictEditor materials", () => {
  it("lets the shared material system paint the page instead of covering it with an opaque local fill", () => {
    const rule = source.match(/\.resolve-page\s*\{([^}]*)\}/)?.[1];
    expect(rule, "missing .resolve-page rule").toBeDefined();
    expect(rule, ".resolve-page covers the shared material").not.toMatch(
      /(?:^|;)\s*background(?:-color)?:/,
    );
    expect(source).toContain('class="resolve-page bg-background"');
  });

  it("routes the bulk menu and fields through glass fills instead of opaque --c-surface/--c-bg", () => {
    expect(source).toContain('class="bulk-menu gp-menu"');
    const menu = source.match(/\.bulk-menu \{([^}]*)\}/)?.[1];
    expect(menu).toBeDefined();
    expect(menu).not.toMatch(/(?:^|;)\s*background(?:-color)?:\s*rgb\(\s*var\(--c-/);
    // The custom resolution box is the shared multi-line field; its macOS glass
    // fill comes from the same owner rule as the select below.
    expect(source).toMatch(/<textarea class="gp-field-multi"/);
    const box = source.match(/\btextarea \{([^}]*)\}/)?.[1] ?? "";
    expect(box).not.toMatch(/background(?:-color)?:|border(?:-radius)?:/);
    expect(appCss).toMatch(/html\.macos :where\([^)]*\.gp-field-multi[^)]*\) \{\s*background-color: var\(--mac-fill-bg\);/);
    // The mobile file picker is the shared select, which takes the macOS glass
    // fill from its owner in app.css rather than an opaque scoped background.
    expect(source).toContain('class="gp-select mobile-file-select"');
    const picker = source.match(/\.mobile-file-select \{([^}]*)\}/g)?.join(" ") ?? "";
    expect(picker).not.toMatch(/background(?:-color)?:/);
    expect(appCss).toMatch(/html\.macos :where\([^)]*\.gp-select[^)]*\) \{\s*background-color: var\(--mac-fill-bg\);/);
  });
});

describe("ConflictEditor rendering", () => {
  it("renders the empty state when no conflicts exist", () => {
    const { body } = render(ConflictEditor);
    expect(body).toContain("No merge conflicts");
    expect(body).not.toContain("working tree is clean");
  });
});

describe("ConflictEditor batch auto-resolve workflow", () => {
  const samplePreview: AutoResolveAllOutcome = {
    apply: false,
    total_conflicted: 3,
    resolved_count: 2,
    applied_count: 0,
    unresolved_count: 1,
    stopped_on_error: null,
    policy: null,
    files: [
      {
        file_path: "src/imports.rs",
        revision: "rev-imports",
        resolved: true,
        applied: false,
        staged: false,
        tier: "Tier1Imports",
        reason: null,
      },
      {
        file_path: "src/lib.rs",
        revision: "rev-lib",
        resolved: true,
        applied: false,
        staged: false,
        tier: "Tier2DevMapSymbolDisjoint",
        reason: null,
      },
      {
        file_path: "src/shared.txt",
        revision: "rev-shared",
        resolved: false,
        applied: false,
        staged: false,
        tier: null,
        reason: "Overlapping or ambiguous edits",
      },
    ],
  };

  it("formats ResolutionTier labels for all tiers and manual fallback", () => {
    expect(resolutionTierLabel("Tier1Imports")).toBe("Tier 1 · Imports");
    expect(resolutionTierLabel("Tier1ManifestJson")).toBe("Tier 1 · JSON manifest");
    expect(resolutionTierLabel("Tier1ManifestToml")).toBe("Tier 1 · TOML manifest");
    expect(resolutionTierLabel("Tier1Lockfile")).toBe("Tier 1 · Lockfile");
    expect(resolutionTierLabel("Tier2DevMapSymbolDisjoint")).toBe("Tier 2 · DevMap symbols");
    expect(resolutionTierLabel(null)).toBe("Manual review");
  });

  it("builds a guarded batch apply request carrying revision tokens only for resolved files", () => {
    const req = buildAutoResolveApplyRequest(samplePreview);
    expect(req).toEqual({
      apply: true,
      expected_revisions: [
        { file_path: "src/imports.rs", revision: "rev-imports" },
        { file_path: "src/lib.rs", revision: "rev-lib" },
      ],
    });
  });

  it("summarizes both preview and applied batch outcomes clearly", () => {
    expect(summarizeAutoResolveOutcome(samplePreview)).toBe(
      "2 of 3 conflicted files deterministically resolvable · 1 require manual review",
    );
    expect(
      summarizeAutoResolveOutcome({ ...samplePreview, apply: true, applied_count: 2 }),
    ).toBe("2 of 2 resolved files staged · 1 remaining for manual review");
  });

  it("exposes an Auto-resolve all preview button, review panel with fail-closed reasons, and explicit confirm step before staging", () => {
    expect(source).toContain("Auto-resolve all");
    expect(source).toContain('aria-label="Batch auto-resolve review"');
    expect(source).toContain("resolutionTierLabel(entry.tier)");
    expect(source).toContain('entry.reason ?? "Requires manual resolution"');
    // Preview must call autoResolveAllConflicts with apply: false (never silently stage).
    const previewFn = source.slice(
      source.indexOf("async function previewAutoResolveAll"),
      source.indexOf("async function confirmAutoResolveAll"),
    );
    expect(previewFn).toContain("apply: false");
    expect(previewFn).not.toContain("apply: true");
    // Confirm step must build expected_revisions, invoke autoResolveAllConflicts, and record the harness policy verdict.
    const confirmFn = source.slice(
      source.indexOf("async function confirmAutoResolveAll"),
      source.indexOf("async function previewAutoResolveCurrentFile"),
    );
    expect(confirmFn).toContain("buildAutoResolveApplyRequest(preview)");
    expect(confirmFn).toContain("autoResolveAllConflicts(repo, request)");
    expect(confirmFn).toContain("harnessStore.recordVerdict(outcome.policy, repo)");
  });
});

describe("ConflictEditor external mergetool and multi-file bulk resolve", () => {
  it("exposes Open in external merge tool button in both the file toolbar and fallback banner", () => {
    const toolbarStart = source.indexOf('<div class="file-toolbar">');
    const toolbarEnd = source.indexOf("</div>", source.indexOf("Save & stage file", toolbarStart));
    expect(toolbarStart).toBeGreaterThan(-1);
    expect(toolbarEnd).toBeGreaterThan(toolbarStart);
    const toolbar = source.slice(toolbarStart, toolbarEnd);
    expect(toolbar).toContain("Open in external merge tool");
    expect(toolbar).toContain("openExternalMergetool");

    const fallbackStart = source.indexOf('<div class="whole-file-actions">');
    const fallbackEnd = source.indexOf("{#if isLoading}", fallbackStart);
    expect(fallbackStart).toBeGreaterThan(-1);
    expect(fallbackEnd).toBeGreaterThan(fallbackStart);
    const fallback = source.slice(fallbackStart, fallbackEnd);
    expect(fallback).toContain("Open in external merge tool");
    expect(fallback).toContain("git config merge.tool");
  });

  it("provides rail multi-select checkboxes and bulk Ours/Theirs resolve actions with confirmation", () => {
    const railStart = source.indexOf('<aside class="file-rail');
    const railEnd = source.indexOf("</aside>", railStart);
    expect(railStart).toBeGreaterThan(-1);
    expect(railEnd).toBeGreaterThan(railStart);
    const rail = source.slice(railStart, railEnd);
    expect(rail).toContain("<Checkbox");
    expect(rail).toContain("Select all");
    expect(rail).toContain("Resolve selected as Ours");
    expect(rail).toContain("Resolve selected as Theirs");
    expect(rail).toContain("Resolve remaining as Ours");
    expect(rail).toContain("Resolve remaining as Theirs");

    const bulkFnStart = source.indexOf("async function runBulkResolve");
    expect(bulkFnStart).toBeGreaterThan(-1);
    const bulkFn = source.slice(bulkFnStart, source.indexOf("</script>", bulkFnStart));
    expect(bulkFn).toContain("askConfirm(");
    expect(bulkFn).toContain("bulkResolveConflicts(");
    expect(bulkFn).toContain("conflictSessions.discard(");
    expect(bulkFn).toContain("repoStore.refresh(");
  });
});

describe("ConflictEditor ODB proposal discovery and handoff", () => {
  it("lists proposals via listConflictProposals instead of truncated nonStandardRefInventory", () => {
    expect(source).toContain("listConflictProposals(repo)");
    expect(source).not.toContain("nonStandardRefInventory");
    expect(source).toContain("{item.requested_by} · {item.resolver} · {item.ref_name}");
  });

  it("consumes pending conflictsProposalRequest handoff and invokes inspectProposal", () => {
    expect(source).toContain("const requestedRef = $conflictsProposalRequest;");
    expect(source).toContain("const refName = takeConflictsProposalRef();");
    expect(source).toContain("proposalPanelOpen = true;");
    expect(source).toContain("selectedProposalRef = refName;");
    expect(source).toContain("void inspectProposal(refName);");
    expect(source).toContain('bind:open={proposalPanelOpen}');
  });

  it("scopes ODB proposal state resets to repository switches via repoScope rather than reviewedRepository refreshes", () => {
    const repoScopeStart = source.indexOf("repoScope(() => $currentRepoPath,");
    const reviewedEffectStart = source.indexOf("void reviewedRepository;");
    const handoffEffectStart = source.indexOf("const requestedRef = $conflictsProposalRequest;");
    expect(repoScopeStart).toBeGreaterThan(-1);
    expect(reviewedEffectStart).toBeGreaterThan(repoScopeStart);
    expect(handoffEffectStart).toBeGreaterThan(reviewedEffectStart);

    // The switch clears the view through the same function as "Exit proposal mode".
    const bodyOf = (name: string) => {
      const start = source.indexOf(`  function ${name}() {`);
      expect(start, name).toBeGreaterThan(-1);
      return source.slice(start, source.indexOf("\n  }\n", start));
    };
    const handler = source.slice(repoScopeStart, reviewedEffectStart);
    expect(handler).toContain("resetProposalWorkspaceState();");
    expect(bodyOf("resetProposalWorkspaceState")).toContain("invalidateProposalTree();");
    const repoScopeBlock = handler + bodyOf("resetProposalWorkspaceState") + bodyOf("invalidateProposalTree");
    expect(repoScopeBlock).toContain("proposalLoadGuard?.cancel()");
    expect(repoScopeBlock).toContain("proposalListGuard?.cancel()");
    expect(repoScopeBlock).toContain("proposalLoading = false");
    expect(repoScopeBlock).toContain("proposalItems = []");
    expect(repoScopeBlock).toContain('selectedProposalRef = ""');
    expect(repoScopeBlock).toContain("proposalSnapshot = null");
    expect(repoScopeBlock).toContain('proposalTargetBranch = ""');
    expect(repoScopeBlock).toContain("proposalChoices = {}");
    expect(repoScopeBlock).toContain("proposalError = null");
    expect(repoScopeBlock).toContain("resolvedProposalTree = null");
    expect(repoScopeBlock).toContain("landedProposal = null");

    const reviewedEffectBlock = source.slice(reviewedEffectStart, handoffEffectStart);
    expect(reviewedEffectBlock).toContain("reviewGuard?.cancel()");
    expect(reviewedEffectBlock).toContain("recoveryFile = null");
    expect(reviewedEffectBlock).toContain("void refreshProposalRefs(false)");
    expect(reviewedEffectBlock).not.toContain("proposalLoadGuard");
    expect(reviewedEffectBlock).not.toContain("proposalLoading");
    expect(reviewedEffectBlock).not.toContain("proposalItems");
    expect(reviewedEffectBlock).not.toContain("selectedProposalRef");
    expect(reviewedEffectBlock).not.toContain("proposalSnapshot");
    expect(reviewedEffectBlock).not.toContain("proposalTargetBranch");
    expect(reviewedEffectBlock).not.toContain("proposalChoices");
    expect(reviewedEffectBlock).not.toContain("proposalError");
    expect(reviewedEffectBlock).not.toContain("resolvedProposalTree");
    expect(reviewedEffectBlock).not.toContain("landedProposal");
  });

  it("guards refreshProposalRefs with a dedicated AsyncGuard to drop out-of-order listings", () => {
    const refreshStart = source.indexOf("async function refreshProposalRefs");
    const inspectStart = source.indexOf("async function inspectProposal");
    expect(refreshStart).toBeGreaterThan(-1);
    expect(inspectStart).toBeGreaterThan(refreshStart);

    const refreshFn = source.slice(refreshStart, inspectStart);
    expect(refreshFn).toContain("proposalListGuard?.cancel()");
    expect(refreshFn).toContain("const guard = createAsyncGuard()");
    expect(refreshFn).toContain("proposalListGuard = guard");
    expect(refreshFn).toContain("if (!guard.isLive() || $currentRepoPath !== repo) return;");
    expect(refreshFn).toContain("guard.isLive() && $currentRepoPath === repo");
  });
});

function makeProposalFile(overrides: {
  file_path?: string;
  proposed_marker_free?: boolean;
  proposed_text?: string | null;
  proposed_state?: ProposalSessionFile["proposed_state"];
  document?: ConflictDocument | null;
  stages?: ProposalSessionFile["snapshot"]["stages"];
  worktree_mode?: string;
}): ProposalSessionFile {
  const filePath = overrides.file_path ?? "src/app.ts";
  const defaultDoc: ConflictDocument = {
    file_path: filePath,
    segments: [{ Conflict: chunk(0, "Unresolved") }],
    total_conflicts: 1,
    marker_size: 7,
    diagnostics: [],
    crlf: false,
    trailing_newline: true,
    final_crlf: false,
    normal_crlf_flags: [],
  };
  const doc = overrides.document === undefined ? defaultDoc : overrides.document;
  return {
    file_path: filePath,
    key: {
      path: filePath,
      base_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      ours_oid: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      theirs_oid: "cccccccccccccccccccccccccccccccccccccccc",
      base_mode: "100644",
      ours_mode: "100644",
      theirs_mode: "100644",
    },
    proposed_mode: "100644",
    proposed_oid: "dddddddddddddddddddddddddddddddddddddddd",
    proposed_marker_free: overrides.proposed_marker_free ?? false,
    proposed_state: overrides.proposed_state ??
      (overrides.proposed_marker_free ? "Resolved" : overrides.proposed_text === null ? "NotShown" : "HasMarkers"),
    proposed_text:
      overrides.proposed_text === undefined
        ? "<<<<<<< HEAD\nours 0\n=======\ntheirs 0\n>>>>>>> feature\n"
        : overrides.proposed_text,
    snapshot: {
      file_path: filePath,
      revision: `rev-${filePath}`,
      operation: "merge",
      document: doc,
      stages: overrides.stages ?? [],
      reason: null,
      worktree_mode: overrides.worktree_mode ?? "100644",
    },
  };
}

function makeProposalSnapshot(files: ProposalSessionFile[]): ProposalSessionSnapshot {
  return {
    repo_path: "/tmp/demo-repo",
    proposal_ref: "refs/waylode/proposals/demo/1",
    proposal_commit_oid: "1111111111111111111111111111111111111111",
    target_branch: "main",
    tip_oid: "2222222222222222222222222222222222222222",
    source_commit_oid: "3333333333333333333333333333333333333333",
    requested_by: "agent-a",
    resolver: "mechanical-pre-resolver",
    files,
  };
}

describe("ConflictEditor unified Pure-ODB proposal workspace", () => {
  it("detects Git conflict markers consistently with backend ConflictResolver rules", () => {
    expect(hasConflictMarkers("clean file\nexport const x = 1;\n")).toBe(false);
    expect(hasConflictMarkers("=======\nnot a conflict marker alone\n")).toBe(false);
    expect(hasConflictMarkers("<<<<<<<HEAD\nmissing space after marker\n")).toBe(false);
    expect(hasConflictMarkers("<<<<<<< HEAD\nours\n")).toBe(true);
    expect(hasConflictMarkers(">>>>>>> feature\n")).toBe(true);
    expect(hasConflictMarkers("|||||||\nbase\n")).toBe(true);
    expect(hasConflictMarkers("<<<<<<<\tbranch\n")).toBe(true);
    expect(hasConflictMarkers("<<<<<<< HEAD\n", 9)).toBe(false);
    expect(hasConflictMarkers("<<<<<<<<< HEAD\n", 9)).toBe(true);
  });

  it("initializes marker-free proposal files to accept_proposal and marker-containing files as unresolved (never Ours)", () => {
    const cleanFile = makeProposalFile({
      file_path: "package.json",
      proposed_marker_free: true,
      proposed_text: '{"name":"demo"}\n',
      document: {
        file_path: "package.json",
        segments: [{ Normal: '{"name":"demo"}\n' }],
        total_conflicts: 0,
        marker_size: 7,
        diagnostics: [],
        crlf: false,
        trailing_newline: true,
        final_crlf: false,
        normal_crlf_flags: [[false]],
      },
    });
    const cleanState = createInitialProposalFileState(cleanFile);
    expect(cleanState.mode).toBe("accept_proposal");
    const cleanEval = evaluateProposalFileResolution(cleanFile, cleanState);
    expect(cleanEval.resolved).toBe(true);
    expect(cleanEval.choice).toBe("AcceptProposal");

    const conflictedFile = makeProposalFile({
      file_path: "src/main.ts",
      proposed_marker_free: false,
    });
    const conflictedState = createInitialProposalFileState(conflictedFile);
    expect(conflictedState.mode).toBe("chunks");
    expect(conflictedState.choices).toEqual(["Unresolved"]);
    const conflictedEval = evaluateProposalFileResolution(conflictedFile, conflictedState);
    expect(conflictedEval.resolved).toBe(false);
    expect(conflictedEval.badge).toBe("0/1");

    const malformedFile = makeProposalFile({
      file_path: "src/broken.ts",
      proposed_marker_free: false,
      proposed_text: "<<<<<<< HEAD\nunclosed conflict\n",
      document: {
        file_path: "src/broken.ts",
        segments: [],
        total_conflicts: 0,
        marker_size: 7,
        diagnostics: ["Unclosed conflict marker at line 1"],
        crlf: false,
        trailing_newline: true,
        final_crlf: false,
        normal_crlf_flags: [],
      },
    });
    const malformedState = createInitialProposalFileState(malformedFile);
    expect(malformedState.mode).toBe("content");
    expect(malformedState.fullText).toContain("<<<<<<< HEAD");
    const malformedEval = evaluateProposalFileResolution(malformedFile, malformedState);
    expect(malformedEval.resolved).toBe(false);
    expect(malformedEval.badge).toBe("Custom · markers");
  });

  it("never counts an unseen file as resolved to empty text", () => {
    // The backend sends no text for a binary, non-UTF-8 or over-128 KiB proposal.
    const large = makeProposalFile({
      file_path: "src/large.ts",
      proposed_marker_free: false,
      proposed_text: null,
      document: null,
    });
    const opened = createInitialProposalFileState(large);
    const status = evaluateProposalFileResolution(large, opened);
    expect(status.resolved).toBe(false);
    expect(status.choice).toBeNull();
    expect(status.reason).toMatch(/Ours|Theirs/);
    expect(buildProposalResolutionsPayload(makeProposalSnapshot([large]), { "src/large.ts": opened })).toBeNull();

    // Text the user typed, or a side they picked, still resolves it.
    expect(evaluateProposalFileResolution(large, { ...opened, fullText: "typed\n" }).choice).toEqual({
      SessionChoice: { Content: "typed\n" },
    });
    expect(evaluateProposalFileResolution(large, { ...opened, mode: "theirs" }).resolved).toBe(true);

    // Emptying a file whose text was shown stays a deliberate choice.
    const shown = makeProposalFile({ file_path: "src/shown.ts", proposed_marker_free: false });
    const emptied = { ...createInitialProposalFileState(shown), mode: "content" as const, fullText: "" };
    expect(evaluateProposalFileResolution(shown, emptied).choice).toEqual({ SessionChoice: { Content: "" } });
  });

  it("preselects only text somebody resolved and the user can read", () => {
    const sideText = makeProposalFile({
      // Modify/delete: Git left the surviving side in place, without markers.
      file_path: "src/kept.ts",
      proposed_marker_free: true,
      proposed_state: "LeftByGit",
      proposed_text: "kept\n",
      document: null,
    });
    const binary = makeProposalFile({ file_path: "logo.png", proposed_text: null, proposed_state: "LeftByGit", document: null });
    const large = makeProposalFile({ file_path: "big.lock", proposed_marker_free: true, proposed_text: null, proposed_state: "NotShown", document: null });
    const link = makeProposalFile({ file_path: "link", proposed_text: null, proposed_state: "NotShown", document: null, worktree_mode: "120000" });
    for (const file of [sideText, binary, large, link]) {
      const opened = createInitialProposalFileState(file);
      expect(evaluateProposalFileResolution(file, opened), file.file_path).toMatchObject({ resolved: false, choice: null });
      expect(buildProposalResolutionsPayload(makeProposalSnapshot([file]), { [file.file_path]: opened })).toBeNull();
      // The user's own click still accepts it.
      expect(evaluateProposalFileResolution(file, { ...opened, mode: "accept_proposal" }).choice).toBe("AcceptProposal");
      expect(describeProposedFile(file)).not.toMatch(/pre-resolved|resolved this file without/);
    }
    const absent = makeProposalFile({ file_path: "gone", proposed_text: null, proposed_state: "Absent", document: null });
    expect(evaluateProposalFileResolution(absent, { ...createInitialProposalFileState(absent), mode: "accept_proposal" }).resolved).toBe(false);
  });

  it("says which side Git kept, so accepting it is an informed choice", () => {
    const file = makeProposalFile({ file_path: "logo.png", proposed_text: null, proposed_state: "LeftByGit", document: null });
    expect(describeProposedFile({ ...file, proposed_oid: file.key.ours_oid })).toMatch(/drops the incoming change/);
    expect(describeProposedFile({ ...file, proposed_oid: file.key.theirs_oid })).toMatch(/drops the current change/);
  });

  it("offers no text for a deleted, unshown or non-regular side", () => {
    const stage = (number: number, text: string | null, mode = "100644") => ({ stage: number, mode, oid: `o${number}`, size: 1, text });
    const file = makeProposalFile({ stages: [stage(1, "base\n"), stage(3, null)] });
    expect(proposalSeedText(file, "ours")).toBeNull();
    expect(proposalSeedUnavailable(file, "ours")).toMatch(/deleted/);
    expect(proposalSeedText(file, "theirs")).toBeNull();
    expect(proposalSeedUnavailable(file, "theirs")).toMatch(/cannot be shown/);
    expect(proposalSeedText(makeProposalFile({ stages: [stage(2, "")] }), "ours")).toBe("");

    for (const mode of ["160000", "120000"]) {
      const special = makeProposalFile({ stages: [stage(2, "target", mode), stage(3, "text\n")] });
      expect(proposalSeedText(special, "ours"), mode).toBeNull();
      const typed = { ...createInitialProposalFileState(special), mode: "content" as const, fullText: "typed\n" };
      expect(evaluateProposalFileResolution(special, typed), mode).toMatchObject({ resolved: false, choice: null });
    }
  });

  it("restores the line endings a textarea drops", () => {
    const edit = (before: string, after: string, crlf = false) => restoreLineEndings(before, after, crlf);
    expect(edit("a\r\nb\r\n", "a\nx\nb\n")).toBe("a\r\nx\r\nb\r\n");
    expect(edit("a\r\nb", "a\nb\nc")).toBe("a\r\nb\r\nc");
    // Mixed files keep every untouched line as it was.
    expect(edit("a\nb\r\nc\nd\r\n", "a\nb\nC\nd\n")).toBe("a\nb\r\nC\nd\r\n");
    expect(edit("a\nb\n", "a\nz\nb\n", true)).toBe("a\nz\nb\n");
    // Emptied, then typed again one key at a time.
    expect(edit("a\r\n", "")).toBe("");
    expect(edit(edit("", "a", true), "a\n", true)).toBe("a\r\n");
    expect(edit("", "a\nb", false)).toBe("a\nb");
    expect(edit("a\r\na\r\na\r\n", "a\na\n")).toBe("a\r\na\r\n");
  });

  it("builds typed ConflictFileResolution payloads and blocks when any file is unresolved, has markers, or exceeds limits", () => {
    const cleanFile = makeProposalFile({
      file_path: "a.json",
      proposed_marker_free: true,
      proposed_text: "{}\n",
      document: null,
    });
    const chunkFile = makeProposalFile({
      file_path: "b.ts",
      proposed_marker_free: false,
    });
    const customFile = makeProposalFile({
      file_path: "c.ts",
      proposed_marker_free: false,
    });
    const oursFile = makeProposalFile({
      file_path: "d.ts",
      proposed_marker_free: false,
    });
    const theirsFile = makeProposalFile({
      file_path: "e.ts",
      proposed_marker_free: false,
    });

    const snapshot = makeProposalSnapshot([cleanFile, chunkFile, customFile, oursFile, theirsFile]);
    const states: Record<string, ProposalFileEditState> = {
      "a.json": createInitialProposalFileState(cleanFile),
      "b.ts": createInitialProposalFileState(chunkFile),
      "c.ts": {
        ...createInitialProposalFileState(customFile),
        mode: "content",
        fullText: "<<<<<<< HEAD\nstill has markers\n",
      },
      "d.ts": { ...createInitialProposalFileState(oursFile), mode: "ours" },
      "e.ts": { ...createInitialProposalFileState(theirsFile), mode: "theirs" },
    };

    expect(buildProposalResolutionsPayload(snapshot, states)).toBeNull();

    // Resolve b.ts with a custom hunk and c.ts with clean full-file text
    states["b.ts"] = {
      ...states["b.ts"],
      choices: [{ Custom: "merged(ours, theirs)" }],
    };
    states["c.ts"] = {
      ...states["c.ts"],
      fullText: "export const fixed = true;\n",
    };

    const ready = buildProposalResolutionsPayload(snapshot, states);
    expect(ready).toEqual([
      { file_path: "a.json", revision: "rev-a.json", choice: "AcceptProposal" },
      { file_path: "b.ts", revision: "rev-b.ts", choice: { SessionChoice: { Chunks: [{ Custom: "merged(ours, theirs)" }] } } },
      { file_path: "c.ts", revision: "rev-c.ts", choice: { SessionChoice: { Content: "export const fixed = true;\n" } } },
      { file_path: "d.ts", revision: "rev-d.ts", choice: { SessionChoice: "Ours" } },
      { file_path: "e.ts", revision: "rev-e.ts", choice: { SessionChoice: "Theirs" } },
    ]);

    // Custom hunk containing markers must be rejected
    states["b.ts"] = {
      ...states["b.ts"],
      choices: [{ Custom: "<<<<<<< HEAD\nbad\n" }],
    };
    expect(buildProposalResolutionsPayload(snapshot, states)).toBeNull();

    // Oversized custom content must be rejected
    states["b.ts"] = { ...states["b.ts"], choices: ["AcceptBothOursFirst"] };
    states["c.ts"] = {
      ...states["c.ts"],
      fullText: "x".repeat(MAX_PROPOSAL_CONTENT_BYTES + 1),
    };
    expect(buildProposalResolutionsPayload(snapshot, states)).toBeNull();
  });

  it("materializes proposal documents without mutating the snapshot document", () => {
    const file = makeProposalFile({ file_path: "src/lib.ts", proposed_marker_free: false });
    const state = createInitialProposalFileState(file);
    state.choices = ["AcceptTheirs"];

    const materialized = materializeProposalDocument(file, state);
    expect(materialized?.segments[0].Conflict?.resolution).toBe("AcceptTheirs");
    expect(file.snapshot.document?.segments[0].Conflict?.resolution).toBe("Unresolved");
  });

  it("holds proposal edits and their unsaved-draft entries together, per repository", () => {
    const files = ["a.ts", "b.ts"].map((file_path) => makeProposalFile({ file_path }));
    const [a, b] = files.map(createInitialProposalFileState);
    const keep = (fileStates: Record<string, ProposalFileEditState>) => ({
      snapshot: makeProposalSnapshot(files),
      fileStates,
      customDrafts: {},
      targetBranch: "main",
      selectedFile: null,
    });
    const edited = { ...a, undo: [a] };

    keepProposalEdits("/repo/one", keep({ "a.ts": edited, "b.ts": b }));
    // Undone edits can still be redone, so they are not nothing.
    keepProposalEdits("/repo/two", keep({ "a.ts": a, "b.ts": { ...b, redo: [b] } }));
    expect(unsavedEditorDrafts()).toEqual([
      { repo: "/repo/one", paths: ["a.ts"] },
      { repo: "/repo/two", paths: ["b.ts"] },
    ]);
    expect(keptProposalEdits("/repo/one")?.fileStates["a.ts"]).toBe(edited);

    keepProposalEdits("/repo/one", keep({ "a.ts": a, "b.ts": b }));
    keepProposalEdits("/repo/two", null);
    expect(unsavedEditorDrafts()).toEqual([]);
    expect(keptProposalEdits("/repo/one")).toBeNull();
    expect(keptProposalEdits("/repo/two")).toBeNull();
    expect(keptProposalEdits(null)).toBeNull();
  });

  it("wires unified proposal workspace to ConflictComparison, previewConflict, and isolated state without touching conflictSessions", () => {
    expect(source).toContain("let inProposalMode = $derived(proposalSnapshot !== null);");
    expect(source).toContain("Exit proposal mode");
    expect(source).toContain("disabled={!allProposalFilesResolved || proposalBuilding || proposalLanding}");
    expect(source).toContain("disabled={!allProposalFilesResolved || proposalLanding || proposalBuilding || !proposalTargetBranch.trim()}");
    expect(source).toContain("proposalFileStates");
    expect(source).toContain("resetProposalWorkspaceState()");
    expect(source).toContain('invoke<string>("cmd_preview_conflict", { document: doc })');
    // A `$state` proxy makes structuredClone throw; harness/conflicts.html mounts the real thing.
    expect(source).not.toMatch(/structuredClone\(/);
  });
});
