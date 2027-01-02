// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { DensityMode, GraphTheme, VisualCommitRow } from "./GraphRenderer";
import { getBranchColor } from "./Palette";
import { authorColor, authorIdentity } from "../authors/authorIdentity";
import type { RefItem } from "../graph/graphDecorations";
import { shortRefLabel } from "../graph/refScope";
import type { SuspectMark } from "../codeintel/suspectsQuery";
import { formatTimestamp, type TimestampStyle } from "../ui/timestampStyle";

/**
 * 2D canvas layout, glyph-width caching, painting, and deterministic
 * hit-testing for commit rows.
 *
 * Both static strip painting and pointer hit-testing compute geometry through
 * `computeCommitRowLayout`, so painted badges/SHAs/chips and pointer hit boxes
 * cannot drift.
 */

export type ChipTone = "neutral" | "accent" | "ok" | "warn" | "danger" | "info";

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface CommitRowChipLayout {
  kind: "supernode-kind" | "conventional" | "suspect" | "merge" | "ref";
  label: string;
  fullTitle: string;
  tone: ChipTone;
  /** Optional custom branch color for `current-branch` ref chips. */
  customColor?: string;
  /** Optional ref item when `kind === "ref"`. */
  ref?: RefItem;
  /** Optional suffix inside tag chips (e.g. `+3`). */
  suffix?: string;
  /** Monospace font for ref chips, UI font for badges. */
  mono: boolean;
  /** Bold weight for HEAD / current-branch / conventional chips. */
  bold: boolean;
  /** Small leading icon glyph type. */
  icon?: "merge" | "head" | "branch" | "remote" | "tag" | "other";
  rect: Rect;
}

export interface HiddenRefsChipLayout {
  count: number;
  hiddenRefs: readonly RefItem[];
  title: string;
  rect: Rect;
}

export interface CommitRowLayout {
  rowRect: Rect;
  /** Short SHA button rect (null when `row.supernode` is present). */
  shaRect: Rect | null;
  shaText: string | null;
  /** Supernode "+N" pill rect in the SHA column. */
  supernodePillRect: Rect | null;
  supernodePillLabel: string | null;
  /** Ordered badges & visible ref chips. */
  chips: CommitRowChipLayout[];
  /** "+N" overflow chip when refs did not all fit. */
  hiddenRefsChip: HiddenRefsChipLayout | null;
  /** Collapsed linear run "+N linear" pill when present. */
  collapsedRunRect: Rect | null;
  collapsedRunLabel: string | null;
  /** Truncated commit summary text & bounding rect. */
  summaryRect: Rect;
  summaryText: string;
  /** Right-aligned truncated author name & bounding rect. */
  authorRect: Rect;
  authorText: string;
  /** Right-aligned formatted timestamp & bounding rect. */
  timestampRect: Rect;
  timestampText: string;
  /** Row-end author avatar disc center & radius. */
  avatar: { x: number; y: number; radius: number; fontPx: number } | null;
}

export type CommitRowHitKind =
  | "sha"
  | "supernode"
  | "collapsed-run"
  | "ref"
  | "hidden-refs"
  | "suspect"
  | "summary"
  | "timestamp"
  | "avatar"
  | "row";

export interface CommitRowHit {
  kind: CommitRowHitKind;
  row: VisualCommitRow;
  rowIndex: number;
  rect: Rect;
  /** Tooltip title when hovering a specific chip, timestamp, or summary. */
  title?: string;
  ref?: RefItem;
}

export interface PaintedRowSample {
  index: number;
  id: string | null;
  sha: string | null;
  summary: string | null;
  skeleton: boolean;
  suspect?: { label: string; title: string } | null;
}

export interface PaintedRowsSummary {
  startIndex: number;
  endIndex: number;
  paintedRowCount: number;
  skeletonRowCount: number;
  emptyRowCount: number;
  samples: PaintedRowSample[];
}

export type TextMeasurer = (font: string, text: string) => number;

const MAX_MEASURE_CACHE_ENTRIES = 4_096;

/**
 * Bounded text-width cache keyed by `font + "\0" + text`.
 *
 * Avoids repeated `ctx.measureText` calls across rows and strip repaints while
 * keeping memory strictly bounded.
 */
export interface TextMeasureCache {
  measure(ctx: CanvasRenderingContext2D | null, font: string, text: string): number;
  clear(): void;
  size(): number;
}

/** Fallback width estimate when running against minimal unit-test contexts without `measureText`. */
function fallbackMeasureText(font: string, text: string): number {
  const match = /(\d+(?:\.\d+)?)px/.exec(font);
  const px = match ? Number(match[1]) : 12;
  const mono = /mono|menlo|consolas|courier/i.test(font);
  return text.length * px * (mono ? 0.6 : 0.56);
}

export function createTextMeasureCache(maxEntries = MAX_MEASURE_CACHE_ENTRIES): TextMeasureCache {
  const map = new Map<string, number>();
  const cap = Math.max(64, maxEntries);

  function measure(ctx: CanvasRenderingContext2D | null, font: string, text: string): number {
    if (text.length === 0) return 0;
    const key = `${font}\u0000${text}`;
    const hit = map.get(key);
    if (hit !== undefined) return hit;

    let width: number;
    if (ctx && typeof ctx.measureText === "function") {
      if (ctx.font !== font) ctx.font = font;
      const measured = ctx.measureText(text)?.width;
      width = typeof measured === "number" && Number.isFinite(measured)
        ? measured
        : fallbackMeasureText(font, text);
    } else {
      width = fallbackMeasureText(font, text);
    }

    if (map.size >= cap) {
      // Drop the oldest quarter in one pass to amortize eviction cost.
      const drop = Math.max(1, Math.floor(cap / 4));
      let removed = 0;
      for (const k of map.keys()) {
        map.delete(k);
        removed += 1;
        if (removed >= drop) break;
      }
    }
    map.set(key, width);
    return width;
  }

  return {
    measure,
    clear: () => map.clear(),
    size: () => map.size,
  };
}

/** Shared conventional-commit tone map matching `CommitRow.svelte`. */
const CONVENTIONAL_TONES: ReadonlyMap<string, ChipTone> = new Map<string, ChipTone>([
  ["feat", "ok"],
  ["fix", "danger"],
  ["refactor", "accent"],
  ["docs", "info"],
  ["chore", "neutral"],
  ["perf", "warn"],
  ["test", "warn"],
  ["build", "info"],
  ["ci", "info"],
]);

export function parseConventionalCommit(msg: string): { type: string; tone: ChipTone } | null {
  const match = msg.match(/^([a-zA-Z]+)(\([^)]+\))?(!)?:\s/);
  if (!match) return null;
  const type = match[1].toLowerCase();
  return { type, tone: CONVENTIONAL_TONES.get(type) ?? "neutral" };
}

/** Same threshold as `CommitRow.svelte:L299`. */
export const SHORT_REF_LABEL = 12;
const LONG_REF_MIN_PX = 72; // 4.5rem
const LONG_REF_MAX_PX = 176; // 11rem

export interface RowTypography {
  uiFont: string;
  uiMediumFont: string;
  monoFont: string;
  chipUiFont: string;
  chipUiBoldFont: string;
  chipMonoFont: string;
  chipMonoBoldFont: string;
  metaFont: string;
  metaMediumFont: string;
  fontPx: number;
  metaPx: number;
  chipPx: number;
}

export function resolveRowTypography(theme: GraphTheme, density: DensityMode): RowTypography {
  const uiFamily =
    theme.fontFamily ?? "ui-sans-serif, system-ui, -apple-system, sans-serif";
  const monoFamily =
    theme.fontMono ??
    'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace';
  const isCompact = density === "compact";
  const fontPx = isCompact ? 11 : 12;
  const metaPx = isCompact ? 10 : 11;
  const chipPx = isCompact ? 10 : 10.5;
  return {
    uiFont: `400 ${fontPx}px ${uiFamily}`,
    uiMediumFont: `500 ${fontPx}px ${uiFamily}`,
    monoFont: `400 ${metaPx}px ${monoFamily}`,
    chipUiFont: `500 ${chipPx}px ${uiFamily}`,
    chipUiBoldFont: `600 ${chipPx}px ${uiFamily}`,
    chipMonoFont: `400 ${chipPx}px ${monoFamily}`,
    chipMonoBoldFont: `600 ${chipPx}px ${monoFamily}`,
    metaFont: `400 ${metaPx}px ${uiFamily}`,
    metaMediumFont: `500 ${metaPx}px ${uiFamily}`,
    fontPx,
    metaPx,
    chipPx,
  };
}

/**
 * Truncates `text` with `"…"` to fit within `maxWidth` CSS pixels using binary
 * search over cached text measurements.
 */
export function truncateText(
  text: string,
  font: string,
  maxWidth: number,
  measure: TextMeasurer,
): string {
  if (!text || maxWidth <= 0) return "";
  if (measure(font, text) <= maxWidth) return text;
  const ellipsis = "…";
  const ellipsisWidth = measure(font, ellipsis);
  if (ellipsisWidth > maxWidth) return "";
  const budget = maxWidth - ellipsisWidth;
  let lo = 0;
  let hi = text.length;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (measure(font, text.slice(0, mid)) <= budget) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return lo > 0 ? `${text.slice(0, lo).trimEnd()}${ellipsis}` : ellipsis;
}

export interface CommitRowLayoutInput {
  row: VisualCommitRow;
  /** Left edge of the commit row region in CSS pixels (typically `graphViewportWidth + 8`). */
  rowX: number;
  /** Top edge of the commit row in canvas viewport/strip CSS pixels. */
  rowY: number;
  /** Width of the commit row region in CSS pixels. */
  rowWidth: number;
  rowHeight: number;
  density: DensityMode;
  timestampStyle: TimestampStyle;
  refs: readonly RefItem[];
  suspect: Pick<SuspectMark, "rank" | "title"> | null;
  theme: GraphTheme;
  measure: TextMeasurer;
}

function refTitle(r: RefItem): string {
  if (r.kind === "tag") {
    if (r.comparedTo) {
      return r.aheadOfBase && r.aheadOfBase > 0
        ? `Tag ${r.name} — ${r.aheadOfBase} commits not in ${r.comparedTo}`
        : `Tag ${r.name} — every commit is already in ${r.comparedTo}`;
    }
    return `Tag ${r.name}`;
  }
  if (r.kind === "other") {
    return `refs/${r.name} — outside branches, remotes and tags`;
  }
  return r.name;
}

/**
 * Pure, deterministic row geometry computation matching `CommitRow.svelte`.
 */
export function computeCommitRowLayout(input: CommitRowLayoutInput): CommitRowLayout {
  const {
    row,
    rowX,
    rowY,
    rowWidth,
    rowHeight,
    density,
    timestampStyle,
    refs,
    suspect,
    theme,
    measure,
  } = input;

  const isCompact = density === "compact";
  const isAbsoluteTime = timestampStyle === "absolute";
  const typo = resolveRowTypography(theme, density);
  const padX = isCompact ? 10 : 12;
  const colGap = isCompact ? 8 : 12;
  const innerGap = 8;
  const chipHeight = isCompact ? 17 : 20;
  const chipY = rowY + (rowHeight - chipHeight) / 2;
  const chipPadX = 6;
  const iconSlot = 12; // 10px icon + 2px gap
  const centerY = rowY + rowHeight / 2;

  const rowRect: Rect = { x: rowX, y: rowY, w: Math.max(0, rowWidth), h: rowHeight };

  // Right-side fixed columns (right to left): avatar, timestamp, author.
  const avatarDiameter = isCompact ? 16 : 20;
  const avatarRadius = avatarDiameter / 2;
  const timestampColW = isCompact
    ? isAbsoluteTime
      ? 74
      : 56
    : isAbsoluteTime
      ? 84
      : 64;
  const authorColW = isCompact ? 96 : 112;
  const shaColW = isCompact ? 64 : 80;

  let rightCursor = rowX + rowWidth - padX;
  const avatarCenterX = rightCursor - avatarRadius;
  const avatar =
    rowWidth >= padX * 2 + avatarDiameter
      ? {
          x: avatarCenterX,
          y: centerY,
          radius: avatarRadius,
          fontPx: isCompact ? 8 : 9,
        }
      : null;
  if (avatar) {
    rightCursor -= avatarDiameter + colGap;
  }

  const timestampX = Math.max(rowX + padX, rightCursor - timestampColW);
  const timestampRect: Rect = { x: timestampX, y: rowY, w: timestampColW, h: rowHeight };
  const timestampText = formatTimestamp(row.timestamp, timestampStyle);
  rightCursor = timestampX - colGap;

  const authorX = Math.max(rowX + padX, rightCursor - authorColW);
  const authorRect: Rect = { x: authorX, y: rowY, w: authorColW, h: rowHeight };
  const authorText = truncateText(row.author_name || "", typo.metaMediumFont, authorColW, measure);
  rightCursor = authorX - colGap;

  // Left-side SHA / supernode pill column.
  let leftCursor = rowX + padX;
  let shaRect: Rect | null = null;
  let shaText: string | null = null;
  let supernodePillRect: Rect | null = null;
  let supernodePillLabel: string | null = null;

  if (row.supernode) {
    supernodePillLabel = `+${row.supernode.commit_count}`;
    const pillW = Math.min(
      shaColW,
      Math.max(24, Math.ceil(measure(typo.chipMonoBoldFont, supernodePillLabel) + chipPadX * 2)),
    );
    supernodePillRect = { x: leftCursor, y: chipY, w: pillW, h: chipHeight };
  } else {
    shaText = row.id.substring(0, 7);
    shaRect = { x: leftCursor, y: rowY + 3, w: shaColW, h: Math.max(12, rowHeight - 6) };
  }
  leftCursor += shaColW + colGap;

  // Middle flex region: badges + ref chips + collapsed run + summary.
  const middleLeft = leftCursor;
  const middleRight = Math.max(middleLeft, rightCursor);
  const middleWidth = Math.max(0, middleRight - middleLeft);
  // Reserve at least 25% of the middle column for the commit summary (`min-w-[25%]`).
  const summaryMinWidth = Math.max(48, Math.floor(middleWidth * 0.25));
  const chipsBudgetRight = Math.max(middleLeft, middleRight - summaryMinWidth);

  const chips: CommitRowChipLayout[] = [];
  let cursor = middleLeft;

  const tryPushBadge = (
    badge: Omit<CommitRowChipLayout, "rect">,
    font: string,
  ): boolean => {
    const iconW = badge.icon ? iconSlot : 0;
    const textW = measure(font, badge.label);
    const w = Math.ceil(textW + iconW + chipPadX * 2);
    if (cursor + w > chipsBudgetRight) return false;
    chips.push({
      ...badge,
      rect: { x: cursor, y: chipY, w, h: chipHeight },
    });
    cursor += w + innerGap;
    return true;
  };

  if (row.supernode) {
    const label =
      row.supernode.kind === "merged_side_branch" ? "collapsed branch" : "collapsed run";
    tryPushBadge(
      {
        kind: "supernode-kind",
        label,
        fullTitle:
          row.supernode.head_commit_id && row.supernode.tail_commit_id
            ? `Click to expand ${row.supernode.commit_count} commits (${row.supernode.head_commit_id.slice(0, 7)}..${row.supernode.tail_commit_id.slice(0, 7)})`
            : `Click to expand ${row.supernode.commit_count} commits`,
        tone: "accent",
        mono: false,
        bold: false,
      },
      typo.chipUiFont,
    );
  }

  const conventional = parseConventionalCommit(row.summary || "");
  if (conventional) {
    tryPushBadge(
      {
        kind: "conventional",
        label: conventional.type,
        fullTitle: conventional.type,
        tone: conventional.tone,
        mono: false,
        bold: true,
      },
      typo.chipUiBoldFont,
    );
  }

  if (suspect) {
    tryPushBadge(
      {
        kind: "suspect",
        label: `suspect #${suspect.rank}`,
        fullTitle: suspect.title,
        tone: "danger",
        mono: false,
        bold: false,
      },
      typo.chipUiFont,
    );
  }

  if (row.is_merge) {
    tryPushBadge(
      {
        kind: "merge",
        label: "merge",
        fullTitle: "Merge commit",
        tone: "accent",
        mono: false,
        bold: false,
        icon: "merge",
      },
      typo.chipUiFont,
    );
  }

  // Ref chips with CommitRow.svelte truncation & whole-chip +N overflow rules.
  let hiddenRefsChip: HiddenRefsChipLayout | null = null;
  if (refs.length > 0 && cursor < chipsBudgetRight) {
    const appearance = theme.appearance ?? "dark";
    const hidden: RefItem[] = [];
    // Reserve space for a potential "+N" chip when multiple refs remain.
    const plusChipReserve = Math.ceil(measure(typo.chipMonoFont, `+${refs.length}`) + chipPadX * 2 + innerGap);

    for (let i = 0; i < refs.length; i++) {
      const r = refs[i];
      const remainingAfter = refs.length - i - 1;
      const rawLabel =
        r.kind === "head"
          ? "HEAD"
          : r.kind === "other"
            ? shortRefLabel(r.name)
            : r.name;
      const isBold = r.kind === "head" || r.kind === "current-branch";
      const font = isBold ? typo.chipMonoBoldFont : typo.chipMonoFont;
      const suffix =
        r.kind === "tag" && r.comparedTo && r.aheadOfBase && r.aheadOfBase > 0
          ? `+${r.aheadOfBase}`
          : undefined;
      const suffixW = suffix ? measure(typo.chipMonoFont, suffix) + 4 : 0;
      const fullTextW = measure(font, rawLabel);
      const naturalW = Math.ceil(chipPadX * 2 + iconSlot + fullTextW + suffixW);

      const isShort = rawLabel.length <= SHORT_REF_LABEL;
      const limitRight = remainingAfter > 0 ? chipsBudgetRight - plusChipReserve : chipsBudgetRight;
      const available = limitRight - cursor;

      let finalW = naturalW;
      let displayLabel = rawLabel;

      if (isShort) {
        if (naturalW > available) {
          hidden.push(...refs.slice(i));
          break;
        }
      } else {
        const clampedMax = Math.min(LONG_REF_MAX_PX, available);
        if (clampedMax < LONG_REF_MIN_PX) {
          hidden.push(...refs.slice(i));
          break;
        }
        finalW = Math.min(naturalW, clampedMax);
        const textBudget = Math.max(8, finalW - chipPadX * 2 - iconSlot - suffixW);
        displayLabel = truncateText(rawLabel, font, textBudget, measure);
      }

      const icon: CommitRowChipLayout["icon"] =
        r.kind === "head"
          ? "head"
          : r.kind === "remote-branch"
            ? "remote"
            : r.kind === "tag"
              ? "tag"
              : r.kind === "other"
                ? "other"
                : "branch";

      const tone: ChipTone =
        r.kind === "head"
          ? "accent"
          : r.kind === "remote-branch"
            ? "info"
            : r.kind === "tag"
              ? "warn"
              : "neutral";

      chips.push({
        kind: "ref",
        label: displayLabel,
        fullTitle: refTitle(r),
        tone,
        customColor:
          r.kind === "current-branch"
            ? getBranchColor(row.color_index, appearance)
            : undefined,
        ref: r,
        suffix,
        mono: true,
        bold: isBold,
        icon,
        rect: { x: cursor, y: chipY, w: finalW, h: chipHeight },
      });
      cursor += finalW + innerGap;
    }

    if (hidden.length > 0) {
      const countLabel = `+${hidden.length}`;
      const countW = Math.ceil(measure(typo.chipMonoFont, countLabel) + chipPadX * 2);
      if (cursor + countW <= chipsBudgetRight) {
        hiddenRefsChip = {
          count: hidden.length,
          hiddenRefs: hidden,
          title: hidden.map((r) => (r.kind === "other" ? `refs/${r.name}` : r.name)).join("\n"),
          rect: { x: cursor, y: chipY, w: countW, h: chipHeight },
        };
        cursor += countW + innerGap;
      }
    }
  }

  // Collapsed linear run pill (`+N linear`).
  let collapsedRunRect: Rect | null = null;
  let collapsedRunLabel: string | null = null;
  if (row.collapsed_run) {
    collapsedRunLabel = `+${row.collapsed_run.count} linear`;
    const runW = Math.ceil(measure(typo.chipMonoFont, collapsedRunLabel) + iconSlot + chipPadX * 2);
    if (cursor + runW <= chipsBudgetRight) {
      collapsedRunRect = { x: cursor, y: chipY, w: runW, h: chipHeight };
      cursor += runW + innerGap;
    }
  }

  // Commit summary takes the remaining space up to `middleRight`.
  const summaryW = Math.max(0, middleRight - cursor);
  const summaryRect: Rect = { x: cursor, y: rowY, w: summaryW, h: rowHeight };
  const rawSummary = row.summary || "No commit message";
  const summaryText = truncateText(rawSummary, typo.uiFont, summaryW, measure);

  return {
    rowRect,
    shaRect,
    shaText,
    supernodePillRect,
    supernodePillLabel,
    chips,
    hiddenRefsChip,
    collapsedRunRect,
    collapsedRunLabel,
    summaryRect,
    summaryText,
    authorRect,
    authorText,
    timestampRect,
    timestampText,
    avatar,
  };
}

function pointInRect(x: number, y: number, r: Rect): boolean {
  return x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h;
}

/**
 * Deterministic hit-testing for a single commit row using its computed layout.
 */
export function hitTestCommitRow(
  x: number,
  y: number,
  row: VisualCommitRow,
  rowIndex: number,
  layout: CommitRowLayout,
  timestampStyle: TimestampStyle,
): CommitRowHit | null {
  if (!pointInRect(x, y, layout.rowRect)) return null;

  if (layout.supernodePillRect && pointInRect(x, y, layout.supernodePillRect)) {
    return {
      kind: "supernode",
      row,
      rowIndex,
      rect: layout.supernodePillRect,
      title: row.supernode
        ? `Expand ${row.supernode.commit_count} collapsed commits`
        : undefined,
    };
  }

  if (layout.shaRect && pointInRect(x, y, layout.shaRect)) {
    return {
      kind: "sha",
      row,
      rowIndex,
      rect: layout.shaRect,
      title: `Click to copy full SHA (${row.id})`,
    };
  }

  if (layout.collapsedRunRect && pointInRect(x, y, layout.collapsedRunRect)) {
    return {
      kind: "collapsed-run",
      row,
      rowIndex,
      rect: layout.collapsedRunRect,
      title: row.collapsed_run
        ? row.collapsed_run.start_id && row.collapsed_run.end_id
          ? `Expand ${row.collapsed_run.count} collapsed linear commits (${row.collapsed_run.start_id.slice(0, 7)}..${row.collapsed_run.end_id.slice(0, 7)})`
          : `Expand ${row.collapsed_run.count} collapsed linear commits`
        : undefined,
    };
  }

  for (const chip of layout.chips) {
    if (pointInRect(x, y, chip.rect)) {
      if (chip.kind === "supernode-kind") {
        return { kind: "supernode", row, rowIndex, rect: chip.rect, title: chip.fullTitle };
      }
      if (chip.kind === "suspect") {
        return { kind: "suspect", row, rowIndex, rect: chip.rect, title: chip.fullTitle };
      }
      if (chip.kind === "ref") {
        return {
          kind: "ref",
          row,
          rowIndex,
          rect: chip.rect,
          title: chip.fullTitle,
          ref: chip.ref,
        };
      }
      return { kind: "row", row, rowIndex, rect: chip.rect, title: chip.fullTitle };
    }
  }

  if (layout.hiddenRefsChip && pointInRect(x, y, layout.hiddenRefsChip.rect)) {
    return {
      kind: "hidden-refs",
      row,
      rowIndex,
      rect: layout.hiddenRefsChip.rect,
      title: layout.hiddenRefsChip.title,
    };
  }

  if (layout.avatar) {
    const dx = x - layout.avatar.x;
    const dy = y - layout.avatar.y;
    const hitR = layout.avatar.radius + 3;
    if (dx * dx + dy * dy <= hitR * hitR) {
      return {
        kind: "avatar",
        row,
        rowIndex,
        rect: {
          x: layout.avatar.x - layout.avatar.radius,
          y: layout.avatar.y - layout.avatar.radius,
          w: layout.avatar.radius * 2,
          h: layout.avatar.radius * 2,
        },
        title: `${row.author_name || "Unknown"}${row.author_email ? ` <${row.author_email}>` : ""}`,
      };
    }
  }

  if (pointInRect(x, y, layout.timestampRect)) {
    return {
      kind: "timestamp",
      row,
      rowIndex,
      rect: layout.timestampRect,
      title:
        timestampStyle === "absolute"
          ? formatTimestamp(row.timestamp, "relative")
          : formatTimestamp(row.timestamp, "absolute"),
    };
  }

  if (pointInRect(x, y, layout.summaryRect)) {
    return {
      kind: "summary",
      row,
      rowIndex,
      rect: layout.summaryRect,
      title: row.summary || undefined,
    };
  }

  return {
    kind: "row",
    row,
    rowIndex,
    rect: layout.rowRect,
  };
}

function traceRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
): void {
  const rad = Math.min(r, w / 2, h / 2);
  ctx.beginPath();
  ctx.moveTo(x + rad, y);
  ctx.lineTo(x + w - rad, y);
  ctx.arcTo(x + w, y, x + w, y + rad, rad);
  ctx.lineTo(x + w, y + h - rad);
  ctx.arcTo(x + w, y + h, x + w - rad, y + h, rad);
  ctx.lineTo(x + rad, y + h);
  ctx.arcTo(x, y + h, x, y + h - rad, rad);
  ctx.lineTo(x, y + rad);
  ctx.arcTo(x, y, x + rad, y, rad);
  ctx.closePath();
}

function toneColors(
  tone: ChipTone,
  theme: GraphTheme,
  customColor?: string,
): { bg: string; border: string; fg: string } {
  if (customColor) {
    return { bg: "transparent", border: customColor, fg: customColor };
  }
  const isLight = theme.appearance === "light";
  const pick = (cssColor: string | undefined, darkFallback: string, lightFallback: string) =>
    cssColor ?? (isLight ? lightFallback : darkFallback);

  switch (tone) {
    case "accent": {
      const fg = theme.selection;
      return { bg: fg, border: fg, fg };
    }
    case "ok": {
      const fg = pick(theme.ok, "rgb(103 210 131)", "rgb(0 113 49)");
      return { bg: fg, border: fg, fg };
    }
    case "warn": {
      const fg = pick(theme.warn, "rgb(239 168 49)", "rgb(126 84 0)");
      return { bg: fg, border: fg, fg };
    }
    case "danger": {
      const fg = pick(theme.danger, "rgb(255 148 149)", "rgb(157 52 59)");
      return { bg: fg, border: fg, fg };
    }
    case "info": {
      const fg = pick(theme.info, "rgb(100 193 255)", "rgb(0 100 149)");
      return { bg: fg, border: fg, fg };
    }
    default: {
      const fg = theme.textPrimary ?? theme.head;
      const border = theme.border ?? theme.muted;
      return { bg: theme.surface ?? theme.nodeStroke, border, fg };
    }
  }
}

function drawChipIcon(
  ctx: CanvasRenderingContext2D,
  icon: NonNullable<CommitRowChipLayout["icon"]>,
  cx: number,
  cy: number,
  color: string,
): void {
  ctx.save();
  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineWidth = 1.1;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  switch (icon) {
    case "head":
      ctx.beginPath();
      ctx.arc(cx, cy, 3.2, 0, Math.PI * 2);
      ctx.stroke();
      ctx.beginPath();
      ctx.arc(cx, cy, 1.1, 0, Math.PI * 2);
      ctx.fill();
      break;
    case "branch":
      ctx.beginPath();
      ctx.moveTo(cx - 2, cy - 3);
      ctx.lineTo(cx - 2, cy + 3);
      ctx.moveTo(cx - 2, cy);
      ctx.lineTo(cx + 2, cy - 2);
      ctx.stroke();
      break;
    case "merge":
      ctx.beginPath();
      ctx.moveTo(cx - 2, cy - 3);
      ctx.lineTo(cx - 2, cy + 3);
      ctx.moveTo(cx + 2, cy - 3);
      ctx.lineTo(cx - 2, cy + 1);
      ctx.stroke();
      break;
    case "remote":
      ctx.beginPath();
      ctx.arc(cx - 1, cy + 0.5, 2.1, Math.PI * 0.7, Math.PI * 1.9);
      ctx.arc(cx + 1.5, cy + 0.8, 1.7, Math.PI * 1.2, Math.PI * 0.5);
      ctx.stroke();
      break;
    case "tag":
      ctx.beginPath();
      ctx.moveTo(cx - 3, cy - 1);
      ctx.lineTo(cx, cy - 3);
      ctx.lineTo(cx + 3, cy);
      ctx.lineTo(cx, cy + 3);
      ctx.lineTo(cx - 3, cy + 1);
      ctx.closePath();
      ctx.stroke();
      break;
    case "other":
      ctx.beginPath();
      ctx.moveTo(cx - 1.5, cy - 3);
      ctx.lineTo(cx - 2.2, cy + 3);
      ctx.moveTo(cx + 1.5, cy - 3);
      ctx.lineTo(cx + 0.8, cy + 3);
      ctx.moveTo(cx - 3, cy - 1);
      ctx.lineTo(cx + 3, cy - 1);
      ctx.moveTo(cx - 3, cy + 1.2);
      ctx.lineTo(cx + 3, cy + 1.2);
      ctx.stroke();
      break;
  }
  ctx.restore();
}

function drawPillChip(
  ctx: CanvasRenderingContext2D,
  rect: Rect,
  label: string,
  font: string,
  tone: ChipTone,
  theme: GraphTheme,
  options?: {
    customColor?: string;
    icon?: CommitRowChipLayout["icon"];
    suffix?: string;
    suffixFont?: string;
    measure?: TextMeasurer;
  },
): void {
  const colors = toneColors(tone, theme, options?.customColor);
  const r = 4;
  const prevAlpha = ctx.globalAlpha ?? 1;

  // Tinted fill (10% alpha for colored tones, subtle surface for neutral).
  if (colors.bg !== "transparent") {
    ctx.fillStyle = colors.bg;
    ctx.globalAlpha = prevAlpha * (tone === "neutral" ? 0.45 : 0.12);
    traceRoundedRect(ctx, rect.x, rect.y, rect.w, rect.h, r);
    ctx.fill();
  }

  // Crisp 1px border.
  ctx.strokeStyle = colors.border;
  ctx.globalAlpha = prevAlpha * (options?.customColor ? 0.9 : tone === "neutral" ? 0.45 : 0.38);
  ctx.lineWidth = 1;
  traceRoundedRect(ctx, rect.x + 0.5, rect.y + 0.5, Math.max(0, rect.w - 1), Math.max(0, rect.h - 1), r);
  ctx.stroke();
  ctx.globalAlpha = prevAlpha;

  const cy = rect.y + rect.h / 2;
  let textX = rect.x + 6;
  if (options?.icon) {
    drawChipIcon(ctx, options.icon, textX + 4, cy, colors.fg);
    textX += 12;
  }

  ctx.fillStyle = colors.fg;
  ctx.font = font;
  ctx.textAlign = "left";
  ctx.textBaseline = "middle";
  ctx.fillText(label, textX, cy + 0.5);

  if (options?.suffix && options.suffixFont && options.measure) {
    const labelW = options.measure(font, label);
    ctx.globalAlpha = prevAlpha * 0.8;
    ctx.font = options.suffixFont;
    ctx.fillText(options.suffix, textX + labelW + 4, cy + 0.5);
    ctx.globalAlpha = prevAlpha;
  }
}

export interface PaintCommitRowStaticOptions {
  row: VisualCommitRow;
  layout: CommitRowLayout;
  density: DensityMode;
  theme: GraphTheme;
  measure: TextMeasurer;
  avatarImage?: CanvasImageSource | null;
}

/**
 * Paints the static, scroll-invariant content of one commit row into a strip
 * or direct canvas surface. Dynamic states (selection, hover, copied check)
 * are painted separately by `paintCommitRowOverlay`.
 */
export function paintCommitRowStatic(
  ctx: CanvasRenderingContext2D,
  options: PaintCommitRowStaticOptions,
): void {
  const { row, layout, density, theme, measure, avatarImage } = options;
  const typo = resolveRowTypography(theme, density);
  const centerY = layout.rowRect.y + layout.rowRect.h / 2;
  const textPrimary = theme.textPrimary ?? theme.head;
  const textMuted = theme.muted;

  ctx.save();
  try {
    // 1. Short SHA or Supernode "+N" pill.
    if (layout.supernodePillRect && layout.supernodePillLabel) {
      drawPillChip(
        ctx,
        layout.supernodePillRect,
        layout.supernodePillLabel,
        typo.chipMonoBoldFont,
        "accent",
        theme,
      );
    } else if (layout.shaRect && layout.shaText) {
      ctx.fillStyle = theme.selection;
      ctx.font = typo.monoFont;
      ctx.textAlign = "left";
      ctx.textBaseline = "middle";
      ctx.fillText(layout.shaText, layout.shaRect.x, centerY + 0.5);
    }

    // 2. Badges & Ref chips.
    for (const chip of layout.chips) {
      const font = chip.mono
        ? chip.bold
          ? typo.chipMonoBoldFont
          : typo.chipMonoFont
        : chip.bold
          ? typo.chipUiBoldFont
          : typo.chipUiFont;
      drawPillChip(ctx, chip.rect, chip.label, font, chip.tone, theme, {
        customColor: chip.customColor,
        icon: chip.icon,
        suffix: chip.suffix,
        suffixFont: typo.chipMonoFont,
        measure,
      });
    }

    // 3. "+N" hidden refs overflow chip.
    if (layout.hiddenRefsChip) {
      drawPillChip(
        ctx,
        layout.hiddenRefsChip.rect,
        `+${layout.hiddenRefsChip.count}`,
        typo.chipMonoFont,
        "neutral",
        theme,
      );
    }

    // 4. Collapsed linear run pill.
    if (layout.collapsedRunRect && layout.collapsedRunLabel) {
      drawPillChip(
        ctx,
        layout.collapsedRunRect,
        layout.collapsedRunLabel,
        typo.chipMonoFont,
        "info",
        theme,
      );
    }

    // 5. Commit summary.
    if (layout.summaryRect.w > 4 && layout.summaryText) {
      ctx.fillStyle = textPrimary;
      ctx.font = typo.uiFont;
      ctx.textAlign = "left";
      ctx.textBaseline = "middle";
      ctx.fillText(layout.summaryText, layout.summaryRect.x, centerY + 0.5);
    }

    // 6. Author name (right-aligned).
    if (layout.authorText) {
      ctx.fillStyle = textMuted;
      ctx.font = typo.metaMediumFont;
      ctx.textAlign = "right";
      ctx.textBaseline = "middle";
      ctx.fillText(layout.authorText, layout.authorRect.x + layout.authorRect.w, centerY + 0.5);
    }

    // 7. Formatted timestamp (right-aligned).
    if (layout.timestampText) {
      ctx.fillStyle = textMuted;
      ctx.font = typo.metaFont;
      ctx.textAlign = "right";
      ctx.textBaseline = "middle";
      ctx.fillText(
        layout.timestampText,
        layout.timestampRect.x + layout.timestampRect.w,
        centerY + 0.5,
      );
    }

    // 8. Row-end author avatar disc.
    if (layout.avatar) {
      const { x, y, radius, fontPx } = layout.avatar;
      const identity = authorIdentity(row.author_name, row.author_email);
      if (avatarImage) {
        ctx.save();
        ctx.beginPath();
        ctx.arc(x, y, radius, 0, Math.PI * 2);
        ctx.clip();
        ctx.drawImage(avatarImage, x - radius, y - radius, radius * 2, radius * 2);
        ctx.restore();
      } else {
        ctx.fillStyle = authorColor(identity.hue);
        ctx.beginPath();
        ctx.arc(x, y, radius, 0, Math.PI * 2);
        ctx.fill();
        if (identity.initials) {
          ctx.fillStyle = "#ffffff";
          const family =
            theme.fontFamily ?? "ui-sans-serif, system-ui, -apple-system, sans-serif";
          ctx.font = `600 ${fontPx}px ${family}`;
          ctx.textAlign = "center";
          ctx.textBaseline = "middle";
          ctx.fillText(identity.initials, x, y + 0.5);
        }
      }
      ctx.strokeStyle = theme.background ?? theme.nodeStroke;
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.arc(x, y, radius + 0.5, 0, Math.PI * 2);
      ctx.stroke();
    }
  } finally {
    ctx.restore();
  }
}

export interface PaintCommitRowOverlayOptions {
  rowRect: Rect;
  shaRect: Rect | null;
  theme: GraphTheme;
  isSelected: boolean;
  isMultiSelected: boolean;
  isHovered: boolean;
  isFocused: boolean;
  isShaHovered: boolean;
  isShaCopied: boolean;
}

/**
 * Rings a branch chip (or a picked row) during graph drag-and-drop: what was
 * picked, where it may land, and the one under the pointer or keyboard.
 */
export function paintBranchChipOverlay(
  ctx: CanvasRenderingContext2D,
  rect: Rect,
  state: "picked" | "valid" | "active",
  theme: GraphTheme,
): void {
  ctx.save();
  try {
    const alpha = ctx.globalAlpha ?? 1;
    traceRoundedRect(ctx, rect.x, rect.y, Math.max(0, rect.w), Math.max(0, rect.h), 6);
    if (state !== "valid") {
      ctx.fillStyle = theme.selection;
      ctx.globalAlpha = alpha * 0.2;
      ctx.fill();
    }
    ctx.strokeStyle = theme.selection;
    ctx.globalAlpha = alpha * (state === "valid" ? 0.55 : 1);
    ctx.lineWidth = state === "valid" ? 1 : 2;
    ctx.stroke();
  } finally {
    ctx.restore();
  }
}

/**
 * Paints dynamic per-frame highlights (selection, multi-selection, hover,
 * focus ring, SHA underline / copied check) on top of blitted static strips.
 */
export function paintCommitRowOverlay(
  ctx: CanvasRenderingContext2D,
  options: PaintCommitRowOverlayOptions,
): void {
  const {
    rowRect,
    shaRect,
    theme,
    isSelected,
    isMultiSelected,
    isHovered,
    isFocused,
    isShaHovered,
    isShaCopied,
  } = options;

  if (!isSelected && !isMultiSelected && !isHovered && !isFocused && !isShaHovered && !isShaCopied) {
    return;
  }

  ctx.save();
  try {
    const prevAlpha = ctx.globalAlpha ?? 1;
    const radius = 8;

    if (isSelected) {
      ctx.fillStyle = theme.selection;
      ctx.globalAlpha = prevAlpha * 0.15;
      traceRoundedRect(ctx, rowRect.x, rowRect.y + 1, rowRect.w, Math.max(0, rowRect.h - 2), radius);
      ctx.fill();
      ctx.strokeStyle = theme.selection;
      ctx.globalAlpha = prevAlpha * 0.35;
      ctx.lineWidth = 1;
      traceRoundedRect(
        ctx,
        rowRect.x + 0.5,
        rowRect.y + 1.5,
        Math.max(0, rowRect.w - 1),
        Math.max(0, rowRect.h - 3),
        radius,
      );
      ctx.stroke();
    } else if (isMultiSelected) {
      ctx.fillStyle = theme.selection;
      ctx.globalAlpha = prevAlpha * 0.1;
      traceRoundedRect(ctx, rowRect.x, rowRect.y + 1, rowRect.w, Math.max(0, rowRect.h - 2), radius);
      ctx.fill();
      ctx.strokeStyle = theme.selection;
      ctx.globalAlpha = prevAlpha * 0.25;
      ctx.lineWidth = 1;
      traceRoundedRect(
        ctx,
        rowRect.x + 0.5,
        rowRect.y + 1.5,
        Math.max(0, rowRect.w - 1),
        Math.max(0, rowRect.h - 3),
        radius,
      );
      ctx.stroke();
    } else if (isHovered) {
      ctx.fillStyle = theme.textPrimary ?? theme.muted;
      ctx.globalAlpha = prevAlpha * 0.055;
      traceRoundedRect(ctx, rowRect.x, rowRect.y + 1, rowRect.w, Math.max(0, rowRect.h - 2), radius);
      ctx.fill();
    }

    if (isFocused) {
      ctx.strokeStyle = theme.selection;
      ctx.globalAlpha = prevAlpha * 0.65;
      ctx.lineWidth = 1.5;
      traceRoundedRect(
        ctx,
        rowRect.x + 1,
        rowRect.y + 2,
        Math.max(0, rowRect.w - 2),
        Math.max(0, rowRect.h - 4),
        radius,
      );
      ctx.stroke();
    }

    ctx.globalAlpha = prevAlpha;

    if (shaRect && (isShaHovered || isShaCopied)) {
      const cy = shaRect.y + shaRect.h / 2;
      if (isShaHovered) {
        ctx.strokeStyle = theme.selection;
        ctx.lineWidth = 1;
        ctx.beginPath();
        ctx.moveTo(shaRect.x, cy + 6.5);
        ctx.lineTo(shaRect.x + Math.min(48, shaRect.w - 14), cy + 6.5);
        ctx.stroke();
      }
      if (isShaCopied) {
        // Crisp green check mark next to the copied SHA.
        const cx = shaRect.x + Math.min(52, shaRect.w - 8);
        ctx.strokeStyle = theme.ok ?? "rgb(103 210 131)";
        ctx.lineWidth = 1.5;
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        ctx.beginPath();
        ctx.moveTo(cx - 3, cy);
        ctx.lineTo(cx - 1, cy + 2.5);
        ctx.lineTo(cx + 3.5, cy - 2.5);
        ctx.stroke();
      }
    }
  } finally {
    ctx.restore();
  }
}

/**
 * Paints explicit skeleton placeholder bars on canvas for a visible row index
 * whose commit data is still loading from `cmd_get_commit_graph_slice`.
 */
export function paintCommitSkeletonRow(
  ctx: CanvasRenderingContext2D,
  rowIndex: number,
  rowX: number,
  rowY: number,
  rowWidth: number,
  rowHeight: number,
  density: DensityMode,
  theme: GraphTheme,
): void {
  if (rowWidth <= 0 || rowHeight <= 0) return;
  const isCompact = density === "compact";
  const padX = isCompact ? 10 : 12;
  const colGap = isCompact ? 8 : 12;
  const barH = isCompact ? 9 : 11;
  const barY = rowY + (rowHeight - barH) / 2;
  const shaW = isCompact ? 46 : 54;
  const avatarR = isCompact ? 8 : 10;
  const timeW = isCompact ? 42 : 50;
  const authorW = isCompact ? 68 : 80;
  // Deterministic subtle width variation per row so placeholders read like commit rows.
  const summaryFrac = 0.36 + ((rowIndex * 17) % 5) * 0.08;

  ctx.save();
  try {
    const prevAlpha = ctx.globalAlpha ?? 1;
    ctx.fillStyle = theme.muted;
    ctx.globalAlpha = prevAlpha * 0.18;

    // SHA bar
    traceRoundedRect(ctx, rowX + padX, barY, shaW, barH, 3);
    ctx.fill();

    // Right-aligned avatar circle, timestamp bar, author bar
    let right = rowX + rowWidth - padX;
    if (rowWidth > 220) {
      ctx.beginPath();
      ctx.arc(right - avatarR, rowY + rowHeight / 2, avatarR, 0, Math.PI * 2);
      ctx.fill();
      right -= avatarR * 2 + colGap;

      traceRoundedRect(ctx, right - timeW, barY, timeW, barH, 3);
      ctx.fill();
      right -= timeW + colGap;

      traceRoundedRect(ctx, right - authorW, barY, authorW, barH, 3);
      ctx.fill();
      right -= authorW + colGap;
    }

    // Summary bar
    const summaryLeft = rowX + padX + (isCompact ? 64 : 80) + colGap;
    const summaryMax = Math.max(0, right - summaryLeft);
    const summaryW = Math.min(summaryMax, Math.max(40, Math.floor(summaryMax * summaryFrac)));
    if (summaryW > 12) {
      traceRoundedRect(ctx, summaryLeft, barY, summaryW, barH, 3);
      ctx.fill();
    }
  } finally {
    ctx.restore();
  }
}
