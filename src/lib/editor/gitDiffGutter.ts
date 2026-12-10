/**
 * CodeMirror 6 Git diff gutter and in-flow hunk expansion extension.
 *
 * Parses staged and unstaged unified diffs from `cmd_get_file_diff` via
 * `parseUnifiedDiff` (`src/lib/diff/wordDiff.ts`), marks added/modified/deleted
 * lines in the gutter, and renders expandable in-flow `Decoration.widget` hunk
 * panels with Stage hunk, Unstage hunk, and Revert hunk actions wired to
 * `buildFilePatchForHunk` -> `repoStore.stageSelectivePatch`.
 */

import { RangeSetBuilder, StateEffect, StateField, type Extension } from "@codemirror/state";
import {
  Decoration,
  EditorView,
  GutterMarker,
  WidgetType,
  gutter,
  type DecorationSet,
} from "@codemirror/view";
import { parseUnifiedDiff, type AnnotatedDiffLine } from "../diff/wordDiff";
import { buildFilePatchForHunk, parseHunkHeaderNumbers, type FilePatch } from "../diff/patchBuilder";

export type DiffLineKind = "added" | "modified" | "deleted";
export type DiffSourceKind = "unstaged" | "staged";

export interface GitDiffHunk {
  id: string;
  source: DiffSourceKind;
  hunkHeaderIndex: number;
  header: string;
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  /** 1-based line number in the current document where this hunk attaches. */
  anchorLine: number;
  kind: DiffLineKind;
  lines: AnnotatedDiffLine[];
  /** Line numbers in the current document covered by this hunk and their change kinds. */
  affectedLines: Array<{ line: number; kind: DiffLineKind }>;
  /** Whether this hunk came from live unsaved edits rather than `cmd_get_file_diff`. */
  live?: boolean;
}

export interface GitDiffModel {
  unstagedParsed: AnnotatedDiffLine[];
  stagedParsed: AnnotatedDiffLine[];
  hunks: GitDiffHunk[];
  /** 1-based line number -> marker info for the gutter. */
  lineMarkers: Map<
    number,
    {
      kind: DiffLineKind;
      source: DiffSourceKind;
      bothSides: boolean;
      hunkId: string;
    }
  >;
}

export interface GitDiffCallbacks {
  onStageHunk: (hunk: GitDiffHunk, patch: FilePatch) => void | Promise<void>;
  onUnstageHunk: (hunk: GitDiffHunk, patch: FilePatch) => void | Promise<void>;
  onRevertHunk: (hunk: GitDiffHunk) => void | Promise<void>;
}

const EMPTY_MODEL: GitDiffModel = {
  unstagedParsed: [],
  stagedParsed: [],
  hunks: [],
  lineMarkers: new Map(),
};

/**
 * Extracts structured hunks and per-line change classifications from a unified
 * diff string using `parseUnifiedDiff`.
 */
export function extractGitDiffHunks(
  rawDiff: string | null | undefined,
  source: DiffSourceKind,
): { parsed: AnnotatedDiffLine[]; hunks: GitDiffHunk[] } {
  if (!rawDiff || !rawDiff.trim()) {
    return { parsed: [], hunks: [] };
  }
  const parsed = parseUnifiedDiff(rawDiff);
  const hunks: GitDiffHunk[] = [];

  for (let i = 0; i < parsed.length; i += 1) {
    const row = parsed[i];
    if (row.type !== "hdr" || !row.content.startsWith("@@")) continue;

    const nums = parseHunkHeaderNumbers(row.content);
    const bodyLines: AnnotatedDiffLine[] = [];
    let j = i + 1;
    for (; j < parsed.length; j += 1) {
      const next = parsed[j];
      if (next.type === "hdr" && next.content.startsWith("@@")) break;
      if (next.type === "meta" && next.content.startsWith("diff --git ")) break;
      if (next.type === "add" || next.type === "del" || next.type === "ctx") {
        bodyLines.push(next);
      }
    }

    if (bodyLines.length === 0) continue;

    // Group contiguous del/add runs inside the hunk to classify added vs modified vs deleted.
    const affectedLines: Array<{ line: number; kind: DiffLineKind }> = [];
    let hasAdd = false;
    let hasDel = false;
    let idx = 0;
    let lastSeenNewLine = Math.max(1, nums.new_start);

    while (idx < bodyLines.length) {
      const cur = bodyLines[idx];
      if (cur.type === "ctx") {
        if (cur.newNo) lastSeenNewLine = cur.newNo;
        idx += 1;
        continue;
      }

      const dels: AnnotatedDiffLine[] = [];
      const adds: AnnotatedDiffLine[] = [];
      while (idx < bodyLines.length && bodyLines[idx].type === "del") {
        dels.push(bodyLines[idx]);
        hasDel = true;
        idx += 1;
      }
      while (idx < bodyLines.length && bodyLines[idx].type === "add") {
        adds.push(bodyLines[idx]);
        hasAdd = true;
        idx += 1;
      }

      if (adds.length > 0 && dels.length > 0) {
        const paired = Math.min(adds.length, dels.length);
        for (let k = 0; k < adds.length; k += 1) {
          const lineNo = adds[k].newNo ?? lastSeenNewLine;
          lastSeenNewLine = lineNo;
          affectedLines.push({ line: lineNo, kind: k < paired ? "modified" : "added" });
        }
      } else if (adds.length > 0) {
        for (const a of adds) {
          const lineNo = a.newNo ?? lastSeenNewLine;
          lastSeenNewLine = lineNo;
          affectedLines.push({ line: lineNo, kind: "added" });
        }
      } else if (dels.length > 0) {
        // Pure deletion attaches to the following new-side line (or last seen line).
        const nextCtx = bodyLines[idx];
        const anchor = nextCtx?.newNo ?? Math.max(1, lastSeenNewLine);
        affectedLines.push({ line: anchor, kind: "deleted" });
      }
    }

    if (affectedLines.length === 0) continue;

    const hunkKind: DiffLineKind =
      hasAdd && hasDel ? "modified" : hasAdd ? "added" : "deleted";
    const anchorLine = Math.max(1, affectedLines[0].line);

    hunks.push({
      id: `${source}:${i}`,
      source,
      hunkHeaderIndex: i,
      header: row.content,
      oldStart: nums.old_start,
      oldLines: nums.old_lines,
      newStart: nums.new_start,
      newLines: nums.new_lines,
      anchorLine,
      kind: hunkKind,
      lines: bodyLines,
      affectedLines,
    });
  }

  return { parsed, hunks };
}

/**
 * Lightweight line-level diff between `baseline` and `current` for real-time
 * gutter feedback while typing unsaved edits before saving to disk.
 */
export function computeLiveDraftHunks(baseline: string, current: string): GitDiffHunk[] {
  if (baseline === current) return [];
  const oldLines = baseline.split("\n");
  const newLines = current.split("\n");

  // Trim common prefix and suffix to stay fast on large files.
  let prefix = 0;
  const minLen = Math.min(oldLines.length, newLines.length);
  while (prefix < minLen && oldLines[prefix] === newLines[prefix]) {
    prefix += 1;
  }
  let oldEnd = oldLines.length;
  let newEnd = newLines.length;
  while (
    oldEnd > prefix &&
    newEnd > prefix &&
    oldLines[oldEnd - 1] === newLines[newEnd - 1]
  ) {
    oldEnd -= 1;
    newEnd -= 1;
  }

  const removed = oldLines.slice(prefix, oldEnd);
  const added = newLines.slice(prefix, newEnd);
  if (removed.length === 0 && added.length === 0) return [];

  const body: AnnotatedDiffLine[] = [];
  for (let i = 0; i < removed.length; i += 1) {
    body.push({ type: "del", content: `-${removed[i]}`, oldNo: prefix + i + 1 });
  }
  for (let i = 0; i < added.length; i += 1) {
    body.push({ type: "add", content: `+${added[i]}`, newNo: prefix + i + 1 });
  }

  const affectedLines: Array<{ line: number; kind: DiffLineKind }> = [];
  if (added.length > 0 && removed.length > 0) {
    const paired = Math.min(added.length, removed.length);
    for (let i = 0; i < added.length; i += 1) {
      affectedLines.push({ line: prefix + i + 1, kind: i < paired ? "modified" : "added" });
    }
  } else if (added.length > 0) {
    for (let i = 0; i < added.length; i += 1) {
      affectedLines.push({ line: prefix + i + 1, kind: "added" });
    }
  } else {
    affectedLines.push({ line: Math.max(1, Math.min(prefix + 1, newLines.length)), kind: "deleted" });
  }

  const kind: DiffLineKind =
    added.length > 0 && removed.length > 0
      ? "modified"
      : added.length > 0
        ? "added"
        : "deleted";

  return [
    {
      id: `unstaged:live:${prefix + 1}`,
      source: "unstaged",
      hunkHeaderIndex: -1,
      header: `@@ -${prefix + 1},${removed.length} +${prefix + 1},${added.length} @@ (unsaved)`,
      oldStart: prefix + 1,
      oldLines: removed.length,
      newStart: prefix + 1,
      newLines: added.length,
      anchorLine: affectedLines[0].line,
      kind,
      lines: body,
      affectedLines,
      live: true,
    },
  ];
}

/**
 * Combines unstaged and staged unified diffs (plus optional live draft hunks)
 * into one lookup model for the CodeMirror diff gutter and inline hunk widgets.
 */
export function buildGitDiffModel(
  unstagedRaw: string | null | undefined,
  stagedRaw: string | null | undefined,
  liveDraftHunks: readonly GitDiffHunk[] = [],
): GitDiffModel {
  const unstaged = extractGitDiffHunks(unstagedRaw, "unstaged");
  const staged = extractGitDiffHunks(stagedRaw, "staged");

  const hunks: GitDiffHunk[] = [...staged.hunks, ...unstaged.hunks, ...liveDraftHunks];
  const lineMarkers: GitDiffModel["lineMarkers"] = new Map();

  // Apply staged first, then unstaged/live so unstaged takes primary visual
  // priority while recording `bothSides: true` when a line has both.
  for (const hunk of staged.hunks) {
    for (const item of hunk.affectedLines) {
      lineMarkers.set(item.line, {
        kind: item.kind,
        source: "staged",
        bothSides: false,
        hunkId: hunk.id,
      });
    }
  }
  for (const hunk of [...unstaged.hunks, ...liveDraftHunks]) {
    for (const item of hunk.affectedLines) {
      const prev = lineMarkers.get(item.line);
      lineMarkers.set(item.line, {
        kind: item.kind,
        source: "unstaged",
        bothSides: prev?.source === "staged",
        hunkId: hunk.id,
      });
    }
  }

  return {
    unstagedParsed: unstaged.parsed,
    stagedParsed: staged.parsed,
    hunks,
    lineMarkers,
  };
}

/**
 * Builds the backend `FilePatch` for a given hunk from the current `GitDiffModel`.
 */
export function buildPatchForGitDiffHunk(
  model: GitDiffModel,
  filePath: string,
  hunk: GitDiffHunk,
): FilePatch | null {
  if (hunk.live || hunk.hunkHeaderIndex < 0) return null;
  const parsed = hunk.source === "staged" ? model.stagedParsed : model.unstagedParsed;
  return buildFilePatchForHunk(parsed, filePath, hunk.hunkHeaderIndex);
}

/**
 * Computes the document text after reverting a single unstaged/live hunk in-place.
 */
export function applyRevertHunkToText(text: string, hunk: GitDiffHunk): string | null {
  const lines = text.split("\n");
  const startIdx = Math.max(0, hunk.newStart - 1);
  const oldBody: string[] = [];
  let newBodyCount = 0;

  for (const row of hunk.lines) {
    const content = row.content.length > 0 ? row.content.slice(1) : "";
    if (row.type === "ctx") {
      oldBody.push(content);
      newBodyCount += 1;
    } else if (row.type === "del") {
      oldBody.push(content);
    } else if (row.type === "add") {
      newBodyCount += 1;
    }
  }

  if (startIdx > lines.length) return null;
  const next = [...lines];
  next.splice(startIdx, newBodyCount, ...oldBody);
  return next.join("\n");
}

// ---------------------------------------------------------------------------
// CodeMirror StateEffects, StateFields, Gutter, and In-flow Hunk Widget
// ---------------------------------------------------------------------------

export const setGitDiffModelEffect = StateEffect.define<GitDiffModel>();
export const toggleHunkExpandedEffect = StateEffect.define<string>();
export const setExpandedHunksEffect = StateEffect.define<ReadonlySet<string>>();
export const expandAllHunksEffect = StateEffect.define<boolean>();

export const gitDiffModelField = StateField.define<GitDiffModel>({
  create: () => EMPTY_MODEL,
  update(value, tr) {
    for (const effect of tr.effects) {
      if (effect.is(setGitDiffModelEffect)) {
        return effect.value;
      }
    }
    return value;
  },
});

export const expandedHunksField = StateField.define<Set<string>>({
  create: () => new Set<string>(),
  update(expanded, tr) {
    let next = expanded;
    for (const effect of tr.effects) {
      if (effect.is(setGitDiffModelEffect)) {
        // Keep only hunk ids that still exist in the refreshed model.
        const validIds = new Set(effect.value.hunks.map((h) => h.id));
        const filtered = new Set<string>();
        for (const id of next) {
          if (validIds.has(id)) filtered.add(id);
        }
        next = filtered;
      } else if (effect.is(toggleHunkExpandedEffect)) {
        const copy = new Set(next);
        if (copy.has(effect.value)) copy.delete(effect.value);
        else copy.add(effect.value);
        next = copy;
      } else if (effect.is(setExpandedHunksEffect)) {
        next = new Set(effect.value);
      } else if (effect.is(expandAllHunksEffect)) {
        if (effect.value) {
          const model = tr.state.field(gitDiffModelField);
          next = new Set(model.hunks.map((h) => h.id));
        } else {
          next = new Set();
        }
      }
    }
    return next;
  },
});

class DiffGutterMarker extends GutterMarker {
  constructor(
    readonly kind: DiffLineKind,
    readonly source: DiffSourceKind,
    readonly bothSides: boolean,
    readonly hunkId: string,
    readonly expanded: boolean,
  ) {
    super();
  }

  eq(other: DiffGutterMarker): boolean {
    return (
      other.kind === this.kind &&
      other.source === this.source &&
      other.bothSides === this.bothSides &&
      other.hunkId === this.hunkId &&
      other.expanded === this.expanded
    );
  }

  toDOM(): HTMLElement {
    const el = document.createElement("span");
    el.className = `cm-git-diff-marker cm-git-diff-${this.kind}${
      this.source === "staged" ? " cm-git-diff-staged" : ""
    }${this.expanded ? " cm-git-diff-expanded" : ""}`;
    el.dataset.testid = "git-diff-gutter-marker";
    el.dataset.diffKind = this.kind;
    el.dataset.diffSource = this.source;
    el.dataset.hunkId = this.hunkId;
    const scopeLabel = this.bothSides
      ? "Staged & unstaged"
      : this.source === "staged"
        ? "Staged"
        : "Unstaged";
    el.title = `${scopeLabel} ${this.kind} — click to ${this.expanded ? "collapse" : "expand"} hunk`;
    return el;
  }
}

class InlineHunkWidget extends WidgetType {
  constructor(
    readonly hunk: GitDiffHunk,
    readonly filePath: string,
    readonly model: GitDiffModel,
    readonly readOnly: boolean,
    readonly callbacks: GitDiffCallbacks,
    readonly onClose: (hunkId: string) => void,
  ) {
    super();
  }

  eq(other: InlineHunkWidget): boolean {
    return (
      other.hunk.id === this.hunk.id &&
      other.hunk.header === this.hunk.header &&
      other.hunk.lines.length === this.hunk.lines.length &&
      other.readOnly === this.readOnly
    );
  }

  toDOM(): HTMLElement {
    const container = document.createElement("div");
    container.className = "cm-git-hunk-widget";
    container.dataset.testid = "inline-hunk-widget";
    container.dataset.hunkId = this.hunk.id;
    container.dataset.hunkSource = this.hunk.source;

    const header = document.createElement("div");
    header.className = "cm-git-hunk-header";

    const title = document.createElement("div");
    title.className = "cm-git-hunk-title";

    const badge = document.createElement("span");
    badge.className = `cm-git-hunk-badge ${
      this.hunk.source === "staged"
        ? "cm-git-hunk-badge-staged"
        : "cm-git-hunk-badge-unstaged"
    }`;
    badge.textContent = this.hunk.live
      ? "Unsaved edit"
      : this.hunk.source === "staged"
        ? "Staged"
        : "Unstaged";

    const rangeSpan = document.createElement("span");
    rangeSpan.textContent = this.hunk.header;
    rangeSpan.style.overflow = "hidden";
    rangeSpan.style.textOverflow = "ellipsis";
    rangeSpan.style.whiteSpace = "nowrap";

    title.appendChild(badge);
    title.appendChild(rangeSpan);

    const actions = document.createElement("div");
    actions.className = "cm-git-hunk-actions";

    const patch = buildPatchForGitDiffHunk(this.model, this.filePath, this.hunk);

    if (!this.readOnly && this.hunk.source === "unstaged") {
      if (patch) {
        const stageBtn = document.createElement("button");
        stageBtn.type = "button";
        stageBtn.className = "cm-git-hunk-btn cm-git-hunk-btn-stage";
        stageBtn.dataset.testid = "hunk-action-stage";
        stageBtn.textContent = "Stage hunk";
        stageBtn.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          void this.callbacks.onStageHunk(this.hunk, patch);
        });
        actions.appendChild(stageBtn);
      }

      const revertBtn = document.createElement("button");
      revertBtn.type = "button";
      revertBtn.className = "cm-git-hunk-btn cm-git-hunk-btn-revert";
      revertBtn.dataset.testid = "hunk-action-revert";
      revertBtn.textContent = "Revert hunk";
      revertBtn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        void this.callbacks.onRevertHunk(this.hunk);
      });
      actions.appendChild(revertBtn);
    } else if (!this.readOnly && this.hunk.source === "staged" && patch) {
      const unstageBtn = document.createElement("button");
      unstageBtn.type = "button";
      unstageBtn.className = "cm-git-hunk-btn cm-git-hunk-btn-unstage";
      unstageBtn.dataset.testid = "hunk-action-unstage";
      unstageBtn.textContent = "Unstage hunk";
      unstageBtn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        void this.callbacks.onUnstageHunk(this.hunk, patch);
      });
      actions.appendChild(unstageBtn);
    }

    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "cm-git-hunk-btn";
    closeBtn.setAttribute("aria-label", "Collapse hunk");
    closeBtn.textContent = "×";
    closeBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      container.dispatchEvent(
        new CustomEvent("gp-collapse-hunk", { bubbles: true, detail: this.hunk.id }),
      );
    });
    actions.appendChild(closeBtn);

    header.appendChild(title);
    header.appendChild(actions);

    const body = document.createElement("div");
    body.className = "cm-git-hunk-body";

    for (const row of this.hunk.lines) {
      if (row.type !== "add" && row.type !== "del" && row.type !== "ctx") continue;
      const lineEl = document.createElement("div");
      lineEl.className = `cm-git-hunk-row cm-git-hunk-row-${row.type}`;

      const signEl = document.createElement("span");
      signEl.className = "cm-git-hunk-sign";
      signEl.textContent = row.type === "add" ? "+" : row.type === "del" ? "-" : " ";

      const textEl = document.createElement("span");
      textEl.textContent = row.content.length > 0 ? row.content.slice(1) : "";

      lineEl.appendChild(signEl);
      lineEl.appendChild(textEl);
      body.appendChild(lineEl);
    }

    container.appendChild(header);
    container.appendChild(body);
    return container;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

export function createGitDiffGutterExtension(options: {
  getFilePath: () => string;
  getReadOnly: () => boolean;
  callbacks: GitDiffCallbacks;
}): Extension {
  const hunkWidgetsField = StateField.define<DecorationSet>({
    create: () => Decoration.none,
    update(_decos, tr) {
      const model = tr.state.field(gitDiffModelField);
      const expanded = tr.state.field(expandedHunksField);
      if (expanded.size === 0 || model.hunks.length === 0) {
        return Decoration.none;
      }

      const builder = new RangeSetBuilder<Decoration>();
      const doc = tr.state.doc;
      const activeHunks = model.hunks
        .filter((h) => expanded.has(h.id))
        .map((h) => ({
          hunk: h,
          lineNum: Math.max(1, Math.min(h.anchorLine, doc.lines)),
        }))
        .sort((a, b) => a.lineNum - b.lineNum);

      for (const { hunk, lineNum } of activeHunks) {
        const line = doc.line(lineNum);
        builder.add(
          line.from,
          line.from,
          Decoration.widget({
            widget: new InlineHunkWidget(
              hunk,
              options.getFilePath(),
              model,
              options.getReadOnly(),
              options.callbacks,
              (id) => {
                // Handled via DOM event or dispatched on view; see below.
                const target = document.querySelector(`[data-hunk-id="${CSS.escape(id)}"]`);
                target?.dispatchEvent(
                  new CustomEvent("gp-collapse-hunk", { bubbles: true, detail: id }),
                );
              },
            ),
            block: true,
            side: -1,
          }),
        );
      }
      return builder.finish();
    },
    provide: (f) => EditorView.decorations.from(f),
  });

  const diffGutter = gutter({
    class: "cm-git-diff-gutter",
    lineMarker(view, line) {
      const model = view.state.field(gitDiffModelField);
      if (model.lineMarkers.size === 0) return null;
      const lineNum = view.state.doc.lineAt(line.from).number;
      const info = model.lineMarkers.get(lineNum);
      if (!info) return null;
      const expanded = view.state.field(expandedHunksField).has(info.hunkId);
      return new DiffGutterMarker(
        info.kind,
        info.source,
        info.bothSides,
        info.hunkId,
        expanded,
      );
    },
    lineMarkerChange(update) {
      return update.transactions.some((tr) =>
        tr.effects.some(
          (e) =>
            e.is(setGitDiffModelEffect) ||
            e.is(toggleHunkExpandedEffect) ||
            e.is(setExpandedHunksEffect) ||
            e.is(expandAllHunksEffect),
        ),
      );
    },
    domEventHandlers: {
      click(view, line) {
        const model = view.state.field(gitDiffModelField);
        const lineNum = view.state.doc.lineAt(line.from).number;
        const info = model.lineMarkers.get(lineNum);
        if (!info) return false;
        view.dispatch({ effects: toggleHunkExpandedEffect.of(info.hunkId) });
        return true;
      },
    },
  });

  const collapseListener = EditorView.domEventHandlers({
    "gp-collapse-hunk"(event, view) {
      const id = (event as CustomEvent<string>).detail;
      if (!id) return false;
      view.dispatch({ effects: toggleHunkExpandedEffect.of(id) });
      return true;
    },
  });

  return [
    gitDiffModelField,
    expandedHunksField,
    hunkWidgetsField,
    diffGutter,
    collapseListener,
  ];
}
