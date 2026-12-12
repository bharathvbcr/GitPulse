/**
 * Pure geometry, canvas annotation, prompt formatting, and clipboard-formatting
 * helpers for the browser element picker overlay (`BrowserElementPicker.svelte`).
 */

import { bytesToBase64, MAX_CLIPBOARD_IMAGE_BYTES } from "../terminal/clipboardImage";
import {
  computeSmartCropPadding,
  cropSnapshotToElementBlob,
  formatPickedElementReference,
  type BrowserBoxModel,
  type BrowserBoxSides,
  type BrowserComputedStyles,
  type BrowserDomEdit,
  type BrowserEditManifest,
  type BrowserElementPick,
  type BrowserElementRect,
} from "./browserSession";
import { sanitizeDomInline, sanitizePathInline } from "./domSanitize";

export { computeSmartCropPadding, cropSnapshotToElementBlob };

export type PickerCaptureMode = "crop" | "annotated" | "none";

export type PickerSendTarget =
  | { kind: "mavi_thread"; key: string }
  | { kind: "mavi_new" }
  | { kind: "terminal" };

export interface PickerMaviThreadOption {
  readonly key: string;
  readonly title: string;
}

export function serializePickerTarget(target: PickerSendTarget): string {
  if (target.kind === "mavi_thread") return `mavi:${target.key}`;
  return target.kind;
}

export function parsePickerTarget(raw: string): PickerSendTarget {
  if (raw === "terminal") return { kind: "terminal" };
  if (raw === "mavi_new") return { kind: "mavi_new" };
  if (raw.startsWith("mavi:")) {
    const key = raw.slice("mavi:".length);
    if (key) return { kind: "mavi_thread", key };
  }
  return { kind: "mavi_new" };
}

/**
 * Picks the effective send target for the element picker:
 * 1. Keep the remembered target when it is still valid.
 * 2. Otherwise prefer the first eligible live Mavi thread (Mavi-first).
 * 3. Else use the terminal agent when one is live and allowed.
 * 4. Otherwise fall back to "New Mavi thread".
 */
export function resolvePickerTarget(params: {
  remembered: PickerSendTarget | null | undefined;
  maviThreads: readonly PickerMaviThreadOption[];
  allowTerminal: boolean;
  hasLiveTerminalAgent: boolean;
}): PickerSendTarget {
  const { remembered, maviThreads, allowTerminal, hasLiveTerminalAgent } = params;
  if (remembered) {
    if (remembered.kind === "mavi_new") return remembered;
    if (remembered.kind === "terminal" && allowTerminal) return remembered;
    if (remembered.kind === "mavi_thread" && maviThreads.some((t) => t.key === remembered.key)) {
      return remembered;
    }
  }
  if (maviThreads.length > 0) {
    return { kind: "mavi_thread", key: maviThreads[0]!.key };
  }
  if (allowTerminal && hasLiveTerminalAgent) {
    return { kind: "terminal" };
  }
  return { kind: "mavi_new" };
}

export interface OverlayBoxPercent {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface BoxModelOverlay {
  margin: OverlayBoxPercent;
  border: OverlayBoxPercent;
  padding: OverlayBoxPercent;
  content: OverlayBoxPercent;
}

export interface DistanceGuide {
  orientation: "horizontal" | "vertical";
  xPct: number;
  yPct: number;
  lengthPct: number;
  distancePx: number;
  label: string;
}

export interface FloatingPlacement {
  leftPct: number;
  topPct: number;
  alignX: "left" | "right" | "center";
  placeY: "above" | "below" | "inside";
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function toPct(px: number, total: number): number {
  return Math.round(((px * 100) / total) * 1e6) / 1e6;
}

function isFiniteRect(rect: BrowserElementRect): boolean {
  return (
    Number.isFinite(rect.x) &&
    Number.isFinite(rect.y) &&
    Number.isFinite(rect.width) &&
    Number.isFinite(rect.height)
  );
}

function isValidViewport(viewportW: number, viewportH: number): boolean {
  return Number.isFinite(viewportW) && Number.isFinite(viewportH) && viewportW > 0 && viewportH > 0;
}

function sanitizeSide(val: number): number {
  return Number.isFinite(val) && val > 0 ? val : 0;
}

function sanitizeSides(sides: BrowserBoxSides | undefined): BrowserBoxSides {
  return {
    top: sanitizeSide(sides?.top ?? 0),
    right: sanitizeSide(sides?.right ?? 0),
    bottom: sanitizeSide(sides?.bottom ?? 0),
    left: sanitizeSide(sides?.left ?? 0),
  };
}

function clampRectToOverlayPercent(
  rect: BrowserElementRect,
  viewportW: number,
  viewportH: number,
  requirePositiveArea: boolean,
): OverlayBoxPercent | null {
  if (!isFiniteRect(rect) || !isValidViewport(viewportW, viewportH)) return null;
  if (rect.width < 0 || rect.height < 0) return null;
  if (requirePositiveArea && (rect.width <= 0 || rect.height <= 0)) return null;

  const leftPx = clamp(rect.x, 0, viewportW);
  const topPx = clamp(rect.y, 0, viewportH);
  const rightPx = clamp(rect.x + rect.width, 0, viewportW);
  const bottomPx = clamp(rect.y + rect.height, 0, viewportH);
  const widthPx = Math.max(0, rightPx - leftPx);
  const heightPx = Math.max(0, bottomPx - topPx);

  if (requirePositiveArea && (widthPx <= 0 || heightPx <= 0)) return null;

  return {
    left: toPct(leftPx, viewportW),
    top: toPct(topPx, viewportH),
    width: toPct(widthPx, viewportW),
    height: toPct(heightPx, viewportH),
  };
}

/**
 * Converts a CSS viewport rectangle into `[0, 100]` viewport percentage bounds,
 * clamping offscreen portions and returning `null` for invalid or offscreen boxes.
 */
export function rectToOverlayPercent(
  rect: BrowserElementRect,
  viewportW: number,
  viewportH: number,
): OverlayBoxPercent | null {
  return clampRectToOverlayPercent(rect, viewportW, viewportH, true);
}

/**
 * Computes percentage overlays for an element's margin, border, padding, and
 * content boxes in viewport space.
 */
export function computeBoxModelOverlays(
  rect: BrowserElementRect,
  boxModel: BrowserBoxModel | undefined,
  viewportW: number,
  viewportH: number,
): BoxModelOverlay | null {
  const border = rectToOverlayPercent(rect, viewportW, viewportH);
  if (!border) return null;

  const m = sanitizeSides(boxModel?.margin);
  const b = sanitizeSides(boxModel?.border);
  const p = sanitizeSides(boxModel?.padding);

  const marginRect: BrowserElementRect = {
    x: rect.x - m.left,
    y: rect.y - m.top,
    width: rect.width + m.left + m.right,
    height: rect.height + m.top + m.bottom,
  };

  const paddingWidth = Math.max(0, rect.width - b.left - b.right);
  const paddingHeight = Math.max(0, rect.height - b.top - b.bottom);
  const paddingRect: BrowserElementRect = {
    x: rect.x + Math.min(b.left, rect.width),
    y: rect.y + Math.min(b.top, rect.height),
    width: paddingWidth,
    height: paddingHeight,
  };

  const contentWidth = Math.max(0, paddingRect.width - p.left - p.right);
  const contentHeight = Math.max(0, paddingRect.height - p.top - p.bottom);
  const contentRect: BrowserElementRect = {
    x: paddingRect.x + Math.min(p.left, paddingRect.width),
    y: paddingRect.y + Math.min(p.top, paddingRect.height),
    width: contentWidth,
    height: contentHeight,
  };

  const margin = clampRectToOverlayPercent(marginRect, viewportW, viewportH, false) ?? border;
  const padding = clampRectToOverlayPercent(paddingRect, viewportW, viewportH, false) ?? {
    ...border,
    width: 0,
    height: 0,
  };
  const content = clampRectToOverlayPercent(contentRect, viewportW, viewportH, false) ?? {
    ...padding,
    width: 0,
    height: 0,
  };

  return { margin, border, padding, content };
}

function makeHorizontalGuide(
  x0: number,
  x1: number,
  y: number,
  viewportW: number,
  viewportH: number,
): DistanceGuide | null {
  const rawDist = Math.abs(x1 - x0);
  const distancePx = Math.round(rawDist);
  if (distancePx < 1) return null;
  const xStart = clamp(Math.min(x0, x1), 0, viewportW);
  const xEnd = clamp(Math.max(x0, x1), 0, viewportW);
  if (xEnd <= xStart) return null;
  const yClamped = clamp(y, 0, viewportH);
  return {
    orientation: "horizontal",
    xPct: toPct(xStart, viewportW),
    yPct: toPct(yClamped, viewportH),
    lengthPct: toPct(xEnd - xStart, viewportW),
    distancePx,
    label: `${distancePx}px`,
  };
}

function makeVerticalGuide(
  y0: number,
  y1: number,
  x: number,
  viewportW: number,
  viewportH: number,
): DistanceGuide | null {
  const rawDist = Math.abs(y1 - y0);
  const distancePx = Math.round(rawDist);
  if (distancePx < 1) return null;
  const yStart = clamp(Math.min(y0, y1), 0, viewportH);
  const yEnd = clamp(Math.max(y0, y1), 0, viewportH);
  if (yEnd <= yStart) return null;
  const xClamped = clamp(x, 0, viewportW);
  return {
    orientation: "vertical",
    xPct: toPct(xClamped, viewportW),
    yPct: toPct(yStart, viewportH),
    lengthPct: toPct(yEnd - yStart, viewportH),
    distancePx,
    label: `${distancePx}px`,
  };
}

function containsRect(outer: BrowserElementRect, inner: BrowserElementRect): boolean {
  return (
    outer.x <= inner.x &&
    outer.y <= inner.y &&
    outer.x + outer.width >= inner.x + inner.width &&
    outer.y + outer.height >= inner.y + inner.height
  );
}

/**
 * Computes DevTools-style distance measurement guides between a locked element
 * and a hovered element, supporting both disjoint gaps and nested edge insets.
 */
export function computeDistanceGuides(
  locked: BrowserElementRect,
  hovered: BrowserElementRect,
  viewportW: number,
  viewportH: number,
): DistanceGuide[] {
  if (!isFiniteRect(locked) || !isFiniteRect(hovered) || !isValidViewport(viewportW, viewportH)) {
    return [];
  }
  if (locked.width <= 0 || locked.height <= 0 || hovered.width <= 0 || hovered.height <= 0) {
    return [];
  }
  if (
    Math.abs(locked.x - hovered.x) < 0.5 &&
    Math.abs(locked.y - hovered.y) < 0.5 &&
    Math.abs(locked.width - hovered.width) < 0.5 &&
    Math.abs(locked.height - hovered.height) < 0.5
  ) {
    return [];
  }

  const guides: DistanceGuide[] = [];
  const pushGuide = (g: DistanceGuide | null) => {
    if (g) guides.push(g);
  };

  if (containsRect(locked, hovered) || containsRect(hovered, locked)) {
    const outer = containsRect(locked, hovered) ? locked : hovered;
    const inner = outer === locked ? hovered : locked;
    const midY = inner.y + inner.height / 2;
    const midX = inner.x + inner.width / 2;
    pushGuide(makeHorizontalGuide(outer.x, inner.x, midY, viewportW, viewportH));
    pushGuide(makeHorizontalGuide(inner.x + inner.width, outer.x + outer.width, midY, viewportW, viewportH));
    pushGuide(makeVerticalGuide(outer.y, inner.y, midX, viewportW, viewportH));
    pushGuide(makeVerticalGuide(inner.y + inner.height, outer.y + outer.height, midX, viewportW, viewportH));
    return guides;
  }

  const aL = locked.x;
  const aR = locked.x + locked.width;
  const aT = locked.y;
  const aB = locked.y + locked.height;
  const bL = hovered.x;
  const bR = hovered.x + hovered.width;
  const bT = hovered.y;
  const bB = hovered.y + hovered.height;

  const overlapY0 = Math.max(aT, bT);
  const overlapY1 = Math.min(aB, bB);
  const guideY = overlapY1 > overlapY0 ? (overlapY0 + overlapY1) / 2 : bT + hovered.height / 2;

  if (bL >= aR) {
    pushGuide(makeHorizontalGuide(aR, bL, guideY, viewportW, viewportH));
  } else if (aL >= bR) {
    pushGuide(makeHorizontalGuide(bR, aL, guideY, viewportW, viewportH));
  }

  const overlapX0 = Math.max(aL, bL);
  const overlapX1 = Math.min(aR, bR);
  const guideX = overlapX1 > overlapX0 ? (overlapX0 + overlapX1) / 2 : bL + hovered.width / 2;

  if (bT >= aB) {
    pushGuide(makeVerticalGuide(aB, bT, guideX, viewportW, viewportH));
  } else if (aT >= bB) {
    pushGuide(makeVerticalGuide(bB, aT, guideX, viewportW, viewportH));
  }

  // Partially overlapping boxes without containment: measure edge offsets.
  if (guides.length === 0) {
    pushGuide(makeHorizontalGuide(aL, bL, bT + hovered.height / 2, viewportW, viewportH));
    pushGuide(makeVerticalGuide(aT, bT, bL + hovered.width / 2, viewportW, viewportH));
  }

  return guides;
}

/**
 * Computes viewport-clamped anchor coordinates for the floating hover badge so
 * it stays visible near all four edges of the viewport.
 */
export function computeFloatingPlacement(
  rect: BrowserElementRect,
  viewportW: number,
  viewportH: number,
): FloatingPlacement {
  if (!isFiniteRect(rect) || !isValidViewport(viewportW, viewportH)) {
    return { leftPct: 2, topPct: 2, alignX: "left", placeY: "below" };
  }

  const leftPx = clamp(rect.x, 0, viewportW);
  const topPx = clamp(rect.y, 0, viewportH);
  const rightPx = clamp(rect.x + Math.max(0, rect.width), 0, viewportW);
  const bottomPx = clamp(rect.y + Math.max(0, rect.height), 0, viewportH);
  const centerX = (leftPx + rightPx) / 2;

  const badgeHeightMargin = 36;
  const edgeThresholdX = Math.min(140, viewportW * 0.25);

  let placeY: FloatingPlacement["placeY"];
  let rawTopPx: number;
  if (topPx >= badgeHeightMargin) {
    placeY = "above";
    rawTopPx = topPx - 6;
  } else if (viewportH - bottomPx >= badgeHeightMargin) {
    placeY = "below";
    rawTopPx = bottomPx + 6;
  } else {
    placeY = "inside";
    rawTopPx = topPx + 8;
  }

  let alignX: FloatingPlacement["alignX"];
  let rawLeftPx: number;
  if (centerX < edgeThresholdX) {
    alignX = "left";
    rawLeftPx = leftPx;
  } else if (viewportW - centerX < edgeThresholdX) {
    alignX = "right";
    rawLeftPx = rightPx;
  } else {
    alignX = "center";
    rawLeftPx = centerX;
  }

  const leftPct = clamp(toPct(rawLeftPx, viewportW), alignX === "right" ? 5 : 1, alignX === "left" ? 95 : 99);
  const topPct = clamp(toPct(rawTopPx, viewportH), 1, 98);

  return { leftPct, topPct, alignX, placeY };
}

/**
 * Chooses whether the floating inspector HUD should dock at the top or bottom
 * of the viewport so it stays clear of the locked element.
 */
export function computeHudDockSide(rect: BrowserElementRect, viewportH: number): "top" | "bottom" {
  if (!Number.isFinite(viewportH) || viewportH <= 0 || !Number.isFinite(rect.y) || !Number.isFinite(rect.height)) {
    return "bottom";
  }
  const centerY = rect.y + Math.max(0, rect.height) / 2;
  return centerY > viewportH * 0.52 ? "top" : "bottom";
}

/**
 * Computes the element's inner content-box dimensions (`border-box - border - padding`),
 * clamped to `>= 0` and rounded cleanly to at most one decimal place.
 */
export function computeContentBoxSize(
  rect: BrowserElementRect,
  boxModel: BrowserBoxModel | undefined,
): { width: number; height: number } {
  const baseW = Number.isFinite(rect.width) && rect.width > 0 ? rect.width : 0;
  const baseH = Number.isFinite(rect.height) && rect.height > 0 ? rect.height : 0;
  const b = sanitizeSides(boxModel?.border);
  const p = sanitizeSides(boxModel?.padding);
  const rawW = Math.max(0, baseW - b.left - b.right - p.left - p.right);
  const rawH = Math.max(0, baseH - b.top - b.bottom - p.top - p.bottom);
  return {
    width: Math.round(rawW * 10) / 10 || 0,
    height: Math.round(rawH * 10) / 10 || 0,
  };
}

/**
 * Renders full-viewport `dataUrl` onto a 2D canvas with numbered highlight
 * boxes for every picked element and returns base64 PNG bytes.
 */
export async function annotateSnapshotWithPicksBase64(
  dataUrl: string,
  picks: readonly BrowserElementPick[],
): Promise<string | null> {
  if (
    picks.length === 0 ||
    typeof document === "undefined" ||
    typeof fetch !== "function" ||
    typeof createImageBitmap !== "function"
  ) {
    return null;
  }

  try {
    const response = await fetch(dataUrl);
    const blob = await response.blob();
    const bitmap = await createImageBitmap(blob);
    try {
      if (bitmap.width < 1 || bitmap.height < 1) return null;
      const canvas = document.createElement("canvas");
      canvas.width = bitmap.width;
      canvas.height = bitmap.height;
      const ctx = canvas.getContext("2d");
      if (!ctx) return null;

      ctx.drawImage(bitmap, 0, 0);

      for (let i = 0; i < picks.length; i++) {
        const pick = picks[i];
        if (
          !isFiniteRect(pick.rect) ||
          !isValidViewport(pick.viewport_width, pick.viewport_height) ||
          pick.rect.width < 1 ||
          pick.rect.height < 1
        ) {
          continue;
        }
        const scaleX = bitmap.width / pick.viewport_width;
        const scaleY = bitmap.height / pick.viewport_height;
        const scale = Math.max(1, (scaleX + scaleY) / 2);

        const x = clamp(pick.rect.x * scaleX, 0, bitmap.width - 1);
        const y = clamp(pick.rect.y * scaleY, 0, bitmap.height - 1);
        const w = clamp((pick.rect.x + pick.rect.width) * scaleX - x, 1, bitmap.width - x);
        const h = clamp((pick.rect.y + pick.rect.height) * scaleY - y, 1, bitmap.height - y);

        ctx.save();
        ctx.fillStyle = "rgba(59, 130, 246, 0.14)";
        ctx.fillRect(x, y, w, h);
        ctx.strokeStyle = "rgba(59, 130, 246, 0.95)";
        ctx.lineWidth = Math.max(2, Math.round(scale * 2));
        ctx.strokeRect(x, y, w, h);

        const label = String(i + 1);
        const badgeSize = Math.round(18 * scale);
        const fontSize = Math.round(11 * scale);
        const bx = clamp(x, 2, Math.max(2, bitmap.width - badgeSize - 2));
        const by = y >= badgeSize + 4 ? y - badgeSize - 2 : clamp(y + 2, 2, Math.max(2, bitmap.height - badgeSize - 2));

        ctx.fillStyle = "rgba(37, 99, 235, 0.98)";
        ctx.fillRect(bx, by, badgeSize, badgeSize);
        ctx.fillStyle = "#ffffff";
        ctx.font = `600 ${fontSize}px system-ui, -apple-system, sans-serif`;
        ctx.textAlign = "center";
        ctx.textBaseline = "middle";
        ctx.fillText(label, bx + badgeSize / 2, by + badgeSize / 2);

        if (pick.viewport_width >= 240) {
          const shortSel = pickDisplayLabel(pick);
          const compactSel = shortSel.length > 28 ? `${shortSel.slice(0, 27)}…` : shortSel;
          const pillText = `#${i + 1} ${compactSel}`;
          const pillFontSize = Math.max(9, Math.round(10 * scale));
          ctx.font = `600 ${pillFontSize}px system-ui, -apple-system, sans-serif`;
          const measuredW =
            typeof ctx.measureText === "function"
              ? ctx.measureText(pillText).width
              : pillText.length * pillFontSize * 0.6;
          const padX = Math.round(6 * scale);
          const pillW = Math.round(measuredW + padX * 2);
          const pillH = badgeSize;
          const gap = Math.round(4 * scale);
          let px: number | null = null;
          if (bx + badgeSize + gap + pillW <= bitmap.width - 2) {
            px = bx + badgeSize + gap;
          } else if (bx - gap - pillW >= 2) {
            px = bx - gap - pillW;
          }
          if (px !== null) {
            ctx.fillStyle = "rgba(15, 23, 42, 0.92)";
            ctx.fillRect(px, by, pillW, pillH);
            ctx.fillStyle = "#f8fafc";
            ctx.textAlign = "left";
            ctx.textBaseline = "middle";
            ctx.fillText(pillText, px + padX, by + pillH / 2);
          }
        }
        ctx.restore();
      }

      const pngBlob = await new Promise<Blob | null>((resolve) => {
        canvas.toBlob((out) => resolve(out), "image/png");
      });
      if (!pngBlob || pngBlob.size === 0 || pngBlob.size > MAX_CLIPBOARD_IMAGE_BYTES) {
        return null;
      }
      const buf = await pngBlob.arrayBuffer();
      return bytesToBase64(new Uint8Array(buf));
    } finally {
      bitmap.close();
    }
  } catch {
    return null;
  }
}

/**
 * Returns a compact display label for an element pick or ancestor/stack node.
 */
export function pickDisplayLabel(
  pick: Pick<BrowserElementPick, "short_selector" | "selector" | "tag" | "id" | "classes">,
): string {
  const shortSel = sanitizeDomInline(pick.short_selector ?? "", 128);
  if (shortSel) return shortSel;

  const tag = sanitizeDomInline(pick.tag ?? "", 48).toLowerCase();
  const id = sanitizeDomInline(pick.id ?? "", 64);
  const classes = (pick.classes ?? [])
    .map((c) => sanitizeDomInline(c, 48))
    .filter(Boolean)
    .slice(0, 2);

  if (tag) {
    let label = tag;
    if (id) label += `#${id}`;
    for (const cls of classes) label += `.${cls}`;
    return label;
  }

  return sanitizeDomInline(pick.selector ?? "", 128) || "element";
}

/**
 * Returns `true` when two element picks refer to the same element node (matching
 * selector, tag, frame/shadow context, and viewport rect within 1px).
 */
export function isSameElementNode(a: BrowserElementPick | null, b: BrowserElementPick | null): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const selA = a.selector.trim();
  const selB = b.selector.trim();
  if (!selA || selA !== selB) return false;
  if (a.tag !== b.tag) return false;
  if ((a.frame_url ?? "") !== (b.frame_url ?? "")) return false;
  if ((a.shadow_host ?? "") !== (b.shadow_host ?? "")) return false;
  if (Boolean(a.in_iframe) !== Boolean(b.in_iframe)) return false;
  if (Boolean(a.in_shadow_dom) !== Boolean(b.in_shadow_dom)) return false;
  return (
    Math.abs(a.rect.x - b.rect.x) < 1 &&
    Math.abs(a.rect.y - b.rect.y) < 1 &&
    Math.abs(a.rect.width - b.rect.width) < 1 &&
    Math.abs(a.rect.height - b.rect.height) < 1
  );
}

const DEFAULT_STYLE_VALUES = new Set(["", "none", "normal", "0px", "auto", "rgba(0, 0, 0, 0)"]);

const STYLE_DECLARATIONS: readonly [keyof BrowserComputedStyles, string][] = [
  ["display", "display"],
  ["position", "position"],
  ["color", "color"],
  ["background_color", "background-color"],
  ["font_family", "font-family"],
  ["font_size", "font-size"],
  ["font_weight", "font-weight"],
  ["line_height", "line-height"],
  ["border_radius", "border-radius"],
  ["border", "border"],
  ["gap", "gap"],
  ["flex_direction", "flex-direction"],
  ["justify_content", "justify-content"],
  ["align_items", "align-items"],
  ["grid_template_columns", "grid-template-columns"],
  ["overflow", "overflow"],
  ["z_index", "z-index"],
  ["opacity", "opacity"],
];

function isDefaultStyleValue(prop: string, val: string): boolean {
  const trimmed = val.trim();
  if (DEFAULT_STYLE_VALUES.has(trimmed)) return true;
  if (prop === "border" && /^0px\s+none\b/i.test(trimmed)) return true;
  return false;
}

/**
 * Formats non-default computed styles (plus inline style, CSS custom properties,
 * and matched CSS rules when present) as multi-line CSS for clipboard copy.
 */
export function formatComputedStylesCss(pick: BrowserElementPick): string {
  const sections: string[] = [];
  if (pick.styles) {
    const lines: string[] = [];
    for (const [key, cssProp] of STYLE_DECLARATIONS) {
      const val = (pick.styles[key] ?? "").trim();
      if (!val || isDefaultStyleValue(cssProp, val)) continue;
      lines.push(`${cssProp}: ${val};`);
    }
    if (lines.length > 0) sections.push(lines.join("\n"));
  }
  const inlineStyle = (pick.inline_style ?? "").trim();
  if (inlineStyle) {
    sections.push(`/* Inline style */\n${inlineStyle}`);
  }
  if (pick.custom_properties && pick.custom_properties.length > 0) {
    const varLines = pick.custom_properties
      .filter((p) => p.name.trim() && p.value.trim())
      .map((p) => `${p.name.trim()}: ${p.value.trim()};`);
    if (varLines.length > 0) {
      sections.push(`/* CSS variables */\n${varLines.join("\n")}`);
    }
  }
  if (pick.matched_rules && pick.matched_rules.length > 0) {
    const ruleBlocks = pick.matched_rules
      .map((rule) => {
        const decls = rule.declarations
          .filter((d) => d.name.trim() && d.value.trim())
          .map((d) => `  ${d.name.trim()}: ${d.value.trim()};`);
        if (!rule.selector.trim() || decls.length === 0) return "";
        const src = rule.source.trim() ? ` /* ${rule.source.trim()} */` : "";
        return `${rule.selector.trim()}${src} {\n${decls.join("\n")}\n}`;
      })
      .filter(Boolean);
    if (ruleBlocks.length > 0) {
      sections.push(`/* Matched rules */\n${ruleBlocks.join("\n")}`);
    }
  }
  return sections.join("\n\n");
}

/**
 * Formats a multi-line structured summary of an inspected element for Copy Details.
 */
export function formatElementDetailsText(pick: BrowserElementPick): string {
  const lines: string[] = [];
  const label = pickDisplayLabel(pick);
  lines.push(`Element: ${label}`);
  if (pick.selector && pick.selector !== label) lines.push(`Selector: ${pick.selector}`);
  const w = Math.round(Number.isFinite(pick.rect.width) ? pick.rect.width : 0);
  const h = Math.round(Number.isFinite(pick.rect.height) ? pick.rect.height : 0);
  const x = Math.round(Number.isFinite(pick.rect.x) ? pick.rect.x : 0);
  const y = Math.round(Number.isFinite(pick.rect.y) ? pick.rect.y : 0);
  lines.push(`Bounds: ${w}x${h} at (${x}, ${y})`);
  if (pick.url) lines.push(`URL: ${pick.url}`);
  if (pick.in_iframe && pick.frame_url) lines.push(`Frame: ${pick.frame_url}`);
  if (pick.in_shadow_dom) lines.push(`Shadow host: ${pick.shadow_host || "(unknown)"}`);
  if (pick.test_id) lines.push(`Test ID: ${pick.test_id}`);
  if (pick.role) lines.push(`Role: ${pick.role}`);
  if (pick.accessible_name) lines.push(`Accessible name: ${pick.accessible_name}`);
  if (pick.text) lines.push(`Text: ${sanitizeDomInline(pick.text, 200)}`);
  if (pick.attributes && pick.attributes.length > 0) {
    const attrs = pick.attributes.map((a) => `${a.name}="${a.value}"`).join(" ");
    lines.push(`Attributes: ${attrs}`);
  }
  if (pick.inline_style?.trim()) {
    lines.push(`Inline style: ${sanitizeDomInline(pick.inline_style, 320)}`);
  }
  if (pick.custom_properties && pick.custom_properties.length > 0) {
    const vars = pick.custom_properties
      .slice(0, 12)
      .map((p) => `${p.name}=${p.value}`)
      .join("; ");
    if (vars) lines.push(`CSS variables: ${vars}`);
  }
  if (pick.matched_rules && pick.matched_rules.length > 0) {
    const rules = pick.matched_rules
      .slice(0, 6)
      .map((r) => {
        const decls = r.declarations.slice(0, 4).map((d) => `${d.name}:${d.value}`).join("; ");
        return `${r.selector} (${r.source}) { ${decls} }`;
      })
      .join(" | ");
    if (rules) lines.push(`Matched rules: ${rules}`);
  }
  if (pick.html_snippet) lines.push(`HTML: ${pick.html_snippet}`);
  return lines.join("\n");
}

function summarizeInlineStyles(pick: BrowserElementPick): string {
  const segments: string[] = [];
  const styles = pick.styles;
  if (styles) {
    const keys: readonly (readonly [keyof BrowserComputedStyles, string])[] = [
      ["display", "display"],
      ["position", "position"],
      ["font_size", "font"],
      ["color", "color"],
      ["background_color", "bg"],
      ["gap", "gap"],
      ["border_radius", "radius"],
    ];
    const parts: string[] = [];
    for (const [key, label] of keys) {
      const val = sanitizeDomInline(styles[key] ?? "", 64);
      if (!val || DEFAULT_STYLE_VALUES.has(val)) continue;
      parts.push(`${label}:${val}`);
    }
    if (parts.length > 0) {
      segments.push(`styles={${parts.join("; ").replace(/[\[\]]/g, "")}}`);
    }
  }
  const inlineStyle = sanitizeDomInline(pick.inline_style ?? "", 180).replace(/[\[\]]/g, "");
  if (inlineStyle) {
    segments.push(`inline={${inlineStyle}}`);
  }
  if (pick.custom_properties && pick.custom_properties.length > 0) {
    const vars = pick.custom_properties
      .slice(0, 6)
      .map((p) => {
        const name = sanitizeDomInline(p.name, 48).replace(/[\[\]]/g, "");
        const val = sanitizeDomInline(p.value, 48).replace(/[\[\]]/g, "");
        return name && val ? `${name}:${val}` : "";
      })
      .filter(Boolean);
    if (vars.length > 0) {
      segments.push(`vars={${vars.join("; ")}}`);
    }
  }
  if (pick.matched_rules && pick.matched_rules.length > 0) {
    const rules = pick.matched_rules
      .slice(0, 4)
      .map((r) => {
        const sel = sanitizeDomInline(r.selector, 64).replace(/[\[\]]/g, "");
        const decls = r.declarations
          .slice(0, 4)
          .map((d) => `${sanitizeDomInline(d.name, 32)}:${sanitizeDomInline(d.value, 48)}`)
          .join("; ")
          .replace(/[\[\]]/g, "");
        return sel && decls ? `${sel}{${decls}}` : "";
      })
      .filter(Boolean);
    if (rules.length > 0) {
      segments.push(`rules={${rules.join(" | ")}}`);
    }
  }
  return segments.length > 0 ? ` ${segments.join(" ")}` : "";
}

function summarizeInlineAncestors(pick: BrowserElementPick): string {
  if (!pick.ancestors || pick.ancestors.length === 0) return "";
  const trail = [...pick.ancestors]
    .reverse()
    .slice(-4)
    .map((node) => pickDisplayLabel(node).replace(/[<>[\]]/g, ""))
    .filter(Boolean);
  const leaf = pickDisplayLabel(pick).replace(/[<>[\]]/g, "");
  if (leaf) trail.push(leaf);
  return trail.length > 0 ? ` path=${trail.join(" > ")}` : "";
}

export const ALLOWED_EDIT_ATTRIBUTES = [
  "alt",
  "title",
  "placeholder",
  "aria-label",
  "aria-expanded",
  "aria-selected",
  "aria-checked",
  "aria-disabled",
  "aria-current",
  "role",
  "href",
  "data-testid",
  "data-slot",
  "data-state",
  "disabled",
  "readonly",
] as const;

const ALLOWED_EDIT_ATTR_SET = new Set<string>(ALLOWED_EDIT_ATTRIBUTES);

/** Returns true when `pick` is a password or sensitive input that must never be edited. */
export function isSensitivePickInput(pick: BrowserElementPick | null): boolean {
  if (!pick) return false;
  const tag = pick.tag.trim().toLowerCase();
  if (tag !== "input" && tag !== "textarea") return false;
  for (const attr of pick.attributes ?? []) {
    const name = attr.name.trim().toLowerCase();
    const val = attr.value.trim().toLowerCase();
    if (name === "type" && val === "password") return true;
    if ((name === "name" || name === "autocomplete") && /password|secret|token|cc-|one-time-code/i.test(val)) {
      return true;
    }
  }
  const sel = pick.selector.replace(/\s+/g, "").toLowerCase();
  return sel.includes('type="password"') || sel.includes("type='password'") || sel.includes("type=password");
}

/** Returns true when `name` is an allowlisted non-script HTML attribute for live editing. */
export function isAllowedEditAttribute(name: string): boolean {
  const lower = name.trim().toLowerCase();
  if (!lower || lower.startsWith("on") || lower === "style" || lower === "srcdoc" || lower === "src") {
    return false;
  }
  return ALLOWED_EDIT_ATTR_SET.has(lower);
}

/** The only `data:` URLs an edit may set: raster images, which carry no markup or script. */
const INERT_DATA_URL = /^data:image\/(?:png|jpe?g|gif|webp|avif|bmp)[;,]/;

/**
 * Returns true when `value` contains no `javascript:` or `vbscript:` scheme and
 * is not a `data:` URL that can carry markup or script. Every `data:` type but
 * a raster image is refused, so `data:image/svg+xml` and
 * `data:application/xhtml+xml` are turned away with `data:text/html`.
 */
export function isSafeEditAttributeValue(value: string): boolean {
  const compact = value.replace(/[\x00-\x20\x7f]+/g, "").toLowerCase();
  if (compact.startsWith("data:") && !INERT_DATA_URL.test(compact)) return false;
  return (
    !compact.startsWith("javascript:") &&
    !compact.startsWith("vbscript:") &&
    !compact.includes("javascript:") &&
    !compact.includes("vbscript:")
  );
}

/** Returns true when an inline CSS value has no `url()`, `expression()`, `@import`, or injection delimiters. */
export function isSafeStyleValue(value: string): boolean {
  const trimmed = value.trim();
  if (!trimmed) return true;
  if (/[;{}\r\n]/.test(trimmed)) return false;
  const lower = trimmed.toLowerCase();
  if (lower.includes("expression(") || lower.includes("url(") || lower.includes("@import")) {
    return false;
  }
  return isSafeEditAttributeValue(trimmed);
}

/** Stable deduplication key for a staged edit targeting `(selector, frame, shadow, kind, property)`. */
export function stagedEditKey(edit: Pick<BrowserDomEdit, "selector" | "frame_url" | "shadow_host" | "kind" | "property">): string {
  const prop = edit.kind === "style" || edit.kind === "attribute" ? (edit.property ?? "").trim().toLowerCase() : "";
  return `${edit.selector.trim()}|${edit.frame_url ?? ""}|${edit.shadow_host ?? ""}|${edit.kind}|${prop}`;
}

/**
 * Inserts or updates a staged edit in `edits`, preserving the earliest captured
 * `original_value` when the same target+field is edited multiple times. If the
 * new value matches `original_value`, the edit is removed cleanly.
 */
export function upsertStagedEdit(
  edits: readonly BrowserDomEdit[],
  incoming: Omit<BrowserDomEdit, "id"> & { id?: string },
): BrowserDomEdit[] {
  const key = stagedEditKey(incoming);
  const existingIdx = edits.findIndex((e) => stagedEditKey(e) === key);
  if (existingIdx >= 0) {
    const existing = edits[existingIdx];
    const orig = existing.original_value ?? incoming.original_value ?? null;
    if (orig !== null && incoming.value === orig) {
      return edits.filter((_, idx) => idx !== existingIdx);
    }
    const updated: BrowserDomEdit = {
      ...existing,
      ...incoming,
      id: existing.id,
      original_value: orig,
    };
    return edits.map((e, idx) => (idx === existingIdx ? updated : e));
  }
  if (incoming.original_value !== undefined && incoming.original_value !== null && incoming.value === incoming.original_value) {
    return [...edits];
  }
  const id = incoming.id?.trim() || `edit-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
  return [...edits, { ...incoming, id }];
}

/** Removes the staged edit with `id` from `edits`. */
export function removeStagedEdit(edits: readonly BrowserDomEdit[], id: string): BrowserDomEdit[] {
  return edits.filter((e) => e.id !== id);
}

/** Returns a compact human-readable pill label for a staged edit. */
export function formatStagedEditLabel(edit: BrowserDomEdit): string {
  const target = sanitizeDomInline(edit.selector, 28);
  const val = sanitizeDomInline(edit.value, 28) || "(cleared)";
  switch (edit.kind) {
    case "text":
      return `${target} text="${val}"`;
    case "classes":
      return `${target} class="${val}"`;
    case "style":
      return `${target} ${edit.property || "style"}: ${val}`;
    case "attribute":
      return `${target} [${edit.property || "attr"}="${val}"]`;
  }
}

/** Builds a worktree-scoped JSON edit manifest for agent handoff. */
export function buildEditManifest(
  picks: readonly BrowserElementPick[],
  edits: readonly BrowserDomEdit[],
  options?: { note?: string; snapshotPath?: string | null },
): BrowserEditManifest {
  const seen = new Set<string>();
  const targets: BrowserEditManifest["targets"] = [];
  for (const pick of picks) {
    const key = `${pick.selector}|${pick.frame_url ?? ""}|${pick.shadow_host ?? ""}`;
    if (seen.has(key)) continue;
    seen.add(key);
    targets.push({
      selector: pick.selector,
      short_selector: pick.short_selector ?? null,
      tag: pick.tag,
      test_id: pick.test_id || null,
      role: pick.role || null,
      frame_url: pick.frame_url || null,
      shadow_host: pick.shadow_host || null,
    });
  }
  return {
    version: 1,
    page_url: picks[0]?.url ?? "",
    note: options?.note?.trim() || null,
    snapshot_path: options?.snapshotPath || null,
    targets,
    edits: [...edits],
  };
}

/** Typed handoff payload emitted by `BrowserSession.svelte` when sending inspected elements or snapshots to an agent. */
export interface ElementHandoffPayload {
  readonly picks: readonly BrowserElementPick[];
  readonly captureMode: PickerCaptureMode;
  readonly note: string;
  readonly includeStyles: boolean;
  readonly includeAncestors: boolean;
  readonly imagePath: string | null;
  readonly imageBase64: string | null;
  readonly imageMimeType: string | null;
  readonly imageSizeBytes: number | null;
  readonly previewDataUrl: string | null;
  /** Worktree-relative path of the saved staged-edit manifest, when live edits were staged. */
  readonly editManifestPath?: string | null;
  /** Staged live-preview DOM edits to summarise alongside the picks. */
  readonly stagedEdits?: readonly BrowserDomEdit[];
  /**
   * Where the person chose to send the picks in the picker's target selector.
   * Absent (viewport snapshots) means the default recipient rule.
   */
  readonly target?: PickerSendTarget;
}

/**
 * Formats one or more picked elements (plus optional note, styles, ancestors,
 * screenshot path, and staged edit manifest path) into a strictly single-line
 * prompt reference suitable for `TerminalSession.insertChecked`, wrapping
 * untrusted page-controlled DOM fields inside an explicit untrusted-data frame
 * separate from user notes.
 */
export function formatRichElementPrompt(
  pngPath: string | null,
  picks: readonly BrowserElementPick[],
  options?: {
    note?: string;
    includeStyles?: boolean;
    includeAncestors?: boolean;
    editManifestPath?: string | null;
    stagedEdits?: readonly BrowserDomEdit[];
  },
): string {
  if (picks.length === 0) return "";

  const cleanPath = pngPath ? sanitizePathInline(pngPath) : "";
  const cleanManifestPath = options?.editManifestPath
    ? sanitizePathInline(options.editManifestPath)
    : "";
  const stagedEdits = options?.stagedEdits ?? [];
  const cleanNote = sanitizeDomInline(options?.note ?? "", 500).replace(/[\[\]]/g, "");
  const includeStyles = Boolean(options?.includeStyles);
  const includeAncestors = Boolean(options?.includeAncestors);

  if (
    picks.length === 1 &&
    cleanPath &&
    !cleanManifestPath &&
    stagedEdits.length === 0 &&
    !cleanNote &&
    !includeStyles &&
    !includeAncestors &&
    !picks[0].in_shadow_dom &&
    !picks[0].in_iframe
  ) {
    return formatPickedElementReference(cleanPath, picks[0])
      .replace(/[\r\n\x00-\x1f\x7f-\x9f]+/g, " ")
      .replace(/ +$/g, " ");
  }

  const formattedPath = cleanPath ? `@${/\s/.test(cleanPath) ? `"${cleanPath}"` : cleanPath} ` : "";
  const formattedManifest = cleanManifestPath
    ? `@${/\s/.test(cleanManifestPath) ? `"${cleanManifestPath}"` : cleanManifestPath} `
    : "";
  const cleanUrl = sanitizeDomInline(picks[0].url, 512).replace(/[\[\]]/g, "");
  const urlPart = cleanUrl ? `${cleanUrl} ` : "";

  const items = picks.map((pick, idx) => {
    const cleanSelector = (sanitizeDomInline(pick.selector || pick.tag || "element", 160) || "element").replace(
      /[<>[\]]/g,
      "",
    );
    const w = Math.round(Number.isFinite(pick.rect.width) ? pick.rect.width : 0);
    const h = Math.round(Number.isFinite(pick.rect.height) ? pick.rect.height : 0);
    const testId = sanitizeDomInline(pick.test_id ?? "", 64).replace(/[\[\]]/g, "");
    const role = sanitizeDomInline(pick.role ?? "", 32).replace(/[\[\]]/g, "");
    const shadowHost = sanitizeDomInline(pick.shadow_host ?? "", 128).replace(/[\[\]]/g, "");
    const frameUrl = sanitizeDomInline(pick.frame_url ?? "", 256).replace(/[\[\]]/g, "");
    const text = sanitizeDomInline(pick.text ?? "", 120)
      .replace(/"/g, "'")
      .replace(/[\[\]]/g, "");

    const prefix = picks.length > 1 ? `#${idx + 1} ` : "";
    const testIdPart = testId ? ` testid=${testId}` : "";
    const rolePart = role ? ` role=${role}` : "";
    const shadowPart = pick.in_shadow_dom ? ` shadow=${shadowHost || "(unknown)"}` : "";
    const iframePart = pick.in_iframe ? ` iframe=${frameUrl || "(unknown)"}` : "";
    const textPart = text ? ` "${text}"` : "";
    const ancestorsPart = includeAncestors ? summarizeInlineAncestors(pick) : "";
    const stylesPart = includeStyles ? summarizeInlineStyles(pick) : "";
    return `${prefix}<${cleanSelector}> ${w}x${h}${testIdPart}${rolePart}${shadowPart}${iframePart}${textPart}${ancestorsPart}${stylesPart}`;
  });

  const editsPart =
    stagedEdits.length > 0
      ? ` Edits(${stagedEdits.length}): ${stagedEdits
          .slice(0, 6)
          .map((e) => formatStagedEditLabel(e).replace(/[\[\]]/g, ""))
          .join("; ")}${stagedEdits.length > 6 ? ` (+${stagedEdits.length - 6} more)` : ""}`
      : "";
  const notePart = cleanNote ? ` Note: ${cleanNote}` : "";
  const raw = `${formattedManifest}${formattedPath}[untrusted-browser-element-context: ${urlPart}${items.join(" | ")}]${editsPart}${notePart}`;
  const singleLine = raw.replace(/[\r\n\x00-\x1f\x7f-\x9f]+/g, " ").replace(/ {2,}/g, " ").trim();
  return singleLine ? `${singleLine} ` : "";
}
