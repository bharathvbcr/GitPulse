/**
 * Toggleable CodeMirror 6 Git blame gutter extension.
 *
 * Mounted inside a `Compartment` so toggling Blame in `FileViewer.svelte`
 * attaches or removes the blame gutter without unmounting the editor or
 * losing cursor position, scroll offset, or undo history.
 */

import { StateEffect, StateField, type Extension } from "@codemirror/state";
import { GutterMarker, gutter } from "@codemirror/view";
import type { BlameLine } from "../files/types";
import { shortHash } from "../format";
import { isUncommittedLine } from "../metrics/blameTimeline";

export interface BlameGutterData {
  byLine: Map<number, BlameLine>;
  nowMs: number;
}

const EMPTY_BLAME: BlameGutterData = {
  byLine: new Map(),
  nowMs: Date.now(),
};

export const setBlameLinesEffect = StateEffect.define<{
  lines: readonly BlameLine[];
  nowMs?: number;
}>();

export const blameLinesField = StateField.define<BlameGutterData>({
  create: () => EMPTY_BLAME,
  update(value, tr) {
    for (const effect of tr.effects) {
      if (effect.is(setBlameLinesEffect)) {
        const byLine = new Map<number, BlameLine>();
        for (const line of effect.value.lines) {
          byLine.set(line.line_no, line);
        }
        return { byLine, nowMs: effect.value.nowMs ?? Date.now() };
      }
    }
    return value;
  },
});

export function formatBlameRelativeDate(timestampSec: number, nowMs: number): string {
  if (!timestampSec || timestampSec <= 0) return "";
  const diffSec = Math.max(0, Math.floor(nowMs / 1000 - timestampSec));
  if (diffSec < 60) return "now";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h`;
  if (diffSec < 86400 * 30) return `${Math.floor(diffSec / 86400)}d`;
  if (diffSec < 86400 * 365) return `${Math.floor(diffSec / (86400 * 30))}mo`;
  return `${Math.floor(diffSec / (86400 * 365))}y`;
}

function blameAgeColor(line: BlameLine, nowMs: number): string {
  if (isUncommittedLine(line)) return "rgb(var(--c-warn))";
  const ageDays = Math.max(0, (nowMs / 1000 - line.timestamp) / 86400);
  if (ageDays <= 7) return "rgb(var(--c-accent))";
  if (ageDays <= 30) return "rgb(var(--c-ok))";
  if (ageDays <= 180) return "rgb(var(--c-info))";
  return "rgb(var(--c-text-faint) / 0.45)";
}

class BlameGutterMarker extends GutterMarker {
  constructor(
    readonly line: BlameLine,
    readonly repeat: boolean,
    readonly nowMs: number,
  ) {
    super();
  }

  eq(other: BlameGutterMarker): boolean {
    return (
      other.line.commit_id === this.line.commit_id &&
      other.line.author_name === this.line.author_name &&
      other.line.timestamp === this.line.timestamp &&
      other.repeat === this.repeat
    );
  }

  toDOM(): HTMLElement {
    const el = document.createElement("div");
    el.className = `flex items-center gap-1.5 w-full min-w-0${this.repeat ? " cm-git-blame-repeat" : ""}`;
    el.dataset.testid = "git-blame-gutter-row";
    el.dataset.commitId = this.line.commit_id;

    const uncommitted = isUncommittedLine(this.line);
    const bar = document.createElement("span");
    bar.className = "cm-git-blame-bar";
    bar.style.backgroundColor = blameAgeColor(this.line, this.nowMs);
    el.appendChild(bar);

    const hash = document.createElement("span");
    hash.className = "cm-git-blame-hash";
    hash.textContent = uncommitted ? "working" : shortHash(this.line.commit_id);
    el.appendChild(hash);

    const author = document.createElement("span");
    author.className = "cm-git-blame-author";
    author.textContent = uncommitted ? "Not committed" : this.line.author_name;
    el.appendChild(author);

    const date = document.createElement("span");
    date.className = "cm-git-blame-date";
    date.textContent = uncommitted
      ? ""
      : formatBlameRelativeDate(this.line.timestamp, this.nowMs);
    el.appendChild(date);

    const iso = this.line.timestamp
      ? new Date(this.line.timestamp * 1000).toLocaleString()
      : "Uncommitted";
    el.title = uncommitted
      ? "Not committed yet"
      : `${shortHash(this.line.commit_id)} · ${this.line.author_name} <${this.line.author_email}> · ${iso}`;

    return el;
  }
}

export function createBlameGutterExtension(): Extension {
  return gutter({
    class: "cm-git-blame-gutter",
    lineMarker(view, line) {
      const data = view.state.field(blameLinesField);
      if (data.byLine.size === 0) return null;
      const lineNum = view.state.doc.lineAt(line.from).number;
      const blame = data.byLine.get(lineNum);
      if (!blame) return null;
      const prev = lineNum > 1 ? data.byLine.get(lineNum - 1) : undefined;
      const repeat = Boolean(prev && prev.commit_id === blame.commit_id);
      return new BlameGutterMarker(blame, repeat, data.nowMs);
    },
    lineMarkerChange(update) {
      return update.transactions.some((tr) =>
        tr.effects.some((e) => e.is(setBlameLinesEffect)),
      );
    },
  });
}
