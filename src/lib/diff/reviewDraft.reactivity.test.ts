// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compileModule } from "svelte/compiler";
import { afterAll, describe, expect, it } from "vitest";
import { moveDraftNote, settledDraftNote } from "./remoteDiffModel";

/**
 * The pull request viewer's own saving effect and drag settlement, cut from the
 * component and run under Svelte's client runtime, which vitest does not load
 * (see `recomputeWhileActive.reactivity.test.ts`). Anchors stand for their keys.
 */
const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const scratch = join(ROOT, "tmp");
mkdirSync(scratch, { recursive: true });
const work = mkdtempSync(join(scratch, "review-draft-"));
afterAll(() => rmSync(work, { recursive: true, force: true }));

const viewer = readFileSync(join(ROOT, "src/lib/components/github/PullRequestDiffViewer.svelte"), "utf8");

function cut(start: string, end: string): string {
  const from = viewer.indexOf(start);
  const to = viewer.indexOf(end, from);
  expect(from).toBeGreaterThan(-1);
  expect(to).toBeGreaterThan(from);
  return viewer.slice(from, to + end.length);
}

/** Opens `first`, types there, drags to `last`, and types on. */
function dragOntoStoredNote(typed: string): Record<string, string>[] {
  const saving = cut("  $effect(() => {\n    const key = activeDraftKey;", "\n  });");
  const settling = cut("  function settleDraftRange(): void {", "\n  }")
    .replace("(): void", "()")
    .replace("get<DiffCommentDraft>", "get");
  const source = `
    import { flushSync } from "svelte";
    const stored = new Map([["last", "stored"]]);
    const composerDraftStore = {
      has: (key) => stored.has(key),
      get: (key) => (stored.has(key) ? { note: stored.get(key) } : undefined),
      set: (key, draft) => stored.set(key, draft.note),
      delete: (key) => stored.delete(key),
    };
    const moveDraftNote = ${moveDraftNote.toString()};
    const settledDraftNote = ${settledDraftNote.toString()};
    const anchorDraftKey = (anchor) => anchor;
    let draftAnchor = $state(null);
    let draftNote = $state("");
    let hydratedDraftKey = null;
    $effect.root(() => {
      const activeDraftKey = $derived(anchorDraftKey(draftAnchor));
      ${saving}
    });
    ${settling}
    const seen = [];
    const see = () => { flushSync(); seen.push(Object.fromEntries(stored)); };
    hydratedDraftKey = "first";
    draftAnchor = "first";
    flushSync();
    draftNote = ${JSON.stringify(typed)};
    see();
    hydratedDraftKey = moveDraftNote(composerDraftStore, "first", "last", hydratedDraftKey);
    draftAnchor = "last";
    see();
    settleDraftRange();
    see();
    draftNote += " more";
    see();
    console.log(JSON.stringify(seen));
  `;
  const compiled = compileModule(source, { generate: "client", filename: "draft.svelte.js" });
  const file = join(work, "draft.mjs");
  writeFileSync(file, compiled.js.code);
  const out = execFileSync(process.execPath, ["--conditions=browser", file], { cwd: ROOT, encoding: "utf8", timeout: 60_000 });
  return JSON.parse(out.trim().split("\n").at(-1) ?? "[]");
}

describe("a review note reopened by dragging onto its lines", () => {
  it("is saved again as it is typed on", () => {
    const [, onTheWay, , typedOn] = dragOntoStoredNote("");
    expect(onTheWay).toEqual({ last: "stored" });
    expect(typedOn).toEqual({ last: "stored more" });
  });

  it("keeps the note typed at the first line, under the new lines", () => {
    const [atFirst, onTheWay, rested, typedOn] = dragOntoStoredNote("typed");
    expect(atFirst).toEqual({ first: "typed", last: "stored" });
    expect(onTheWay).toEqual({ last: "stored" });
    expect(rested).toEqual({ last: "typed\n\nstored" });
    expect(typedOn).toEqual({ last: "typed\n\nstored more" });
  });
});
