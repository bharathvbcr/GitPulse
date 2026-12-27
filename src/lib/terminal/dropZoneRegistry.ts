// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Unified drop-zone hit-testing for OS Finder file drops (`onDragDropEvent`)
 * and in-app Explorer HTML5 file drags (`FileTreePanel`).
 *
 * Why a registry exists:
 * - Tauri's native window drag-drop intercepts OS file drags at the `WKWebView`
 *   level, reporting window coordinates without firing DOM `dragover` / `drop`
 *   on inner elements, and previously raised the full-window "Drop a Git
 *   repository" veil across the entire window.
 * - Registering visible terminal/split panes here lets `nativeShell.ts` hit-test
 *   the cursor in CSS pixels, suppress the repository-open veil while hovering
 *   the terminal dock, highlight center ("attach/paste") vs edge ("split & open
 *   file") regions, and route the drop into the exact pane.
 */

import { writable, type Readable } from "svelte/store";
import { readFileDrag } from "../files/fileDrag";
import type { HostOS } from "../platform";

export type DropRegion = "center" | "left" | "right" | "top" | "bottom";

export interface DropRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface DropZoneTarget {
  id: string;
  getRect: () => DropRect | null;
  isVisible: () => boolean;
  /**
   * The zone's own node. With it, the zone takes a drop only where that node is
   * what the reader sees: not under a dialog, a menu or a floating dock.
   */
  element?: () => Element | null;
  /** Parts of `element` that take no drop, as a selector: the tree a drag came from. */
  excludes?: string;
  /** Whether outer edges may offer a split-open file zone for `paths`. */
  canSplitEdges?: (paths: readonly string[], filesOnly: boolean) => boolean;
  onHover?: (region: DropRegion | null, paths: readonly string[], filesOnly: boolean) => void;
  onDrop: (paths: string[], region: DropRegion, filesOnly: boolean) => boolean;
}

/** Where a drag of files began: a file tree or row, a dock tab, or another app. */
export type FileDragOrigin = "files" | "dock" | "native";

export interface FileDrag {
  paths: string[];
  /** Every path is known to be a file; a folder is attached, never opened. */
  filesOnly: boolean;
  origin: FileDragOrigin;
}

const EDGE_BAND_RATIO = 0.22;

/**
 * Converts the position of a native drag event into CSS pixels matching
 * `Element.getBoundingClientRect()`.
 *
 * Tauri labels every such position physical, but only Windows sends backing
 * pixels (`ScreenToClient`). AppKit's `draggingLocation` and GTK's drag signals
 * are in window points already, and wry passes them on unscaled: dividing those
 * by the scale factor put every drop on a Retina display at half its distance
 * from the corner. `pageZoom` then converts window points into zoomed CSS
 * pixels (inverse of `toWindowPoints` in `browserSession.ts`).
 */
export function nativeDropToCssPoint(
  position: { x: number; y: number },
  host: { os: HostOS; scaleFactor: number; zoom: number },
): { x: number; y: number } {
  const positive = (value: number) => (Number.isFinite(value) && value > 0 ? value : 1);
  const divisor = (host.os === "windows" ? positive(host.scaleFactor) : 1) * positive(host.zoom);
  return { x: position.x / divisor, y: position.y / divisor };
}

/**
 * Classifies a CSS-pixel cursor point inside `rect` into `"center"` or one of
 * the four outer 22% split edges (`"left" | "right" | "top" | "bottom"`).
 */
export function classifyDropRegion(
  point: { x: number; y: number },
  rect: DropRect,
  allowEdges = true,
): DropRegion | null {
  if (rect.width <= 0 || rect.height <= 0) return null;
  if (
    point.x < rect.left ||
    point.x > rect.left + rect.width ||
    point.y < rect.top ||
    point.y > rect.top + rect.height
  ) {
    return null;
  }
  if (!allowEdges) return "center";

  const rx = (point.x - rect.left) / rect.width;
  const ry = (point.y - rect.top) / rect.height;
  const distLeft = rx;
  const distRight = 1 - rx;
  const distTop = ry;
  const distBottom = 1 - ry;
  const minEdge = Math.min(distLeft, distRight, distTop, distBottom);

  if (minEdge >= EDGE_BAND_RATIO) return "center";
  if (minEdge === distLeft) return "left";
  if (minEdge === distRight) return "right";
  if (minEdge === distTop) return "top";
  return "bottom";
}

export interface DropZoneRegistry {
  register: (target: DropZoneTarget) => () => void;
  hoverCssPoint: (
    point: { x: number; y: number },
    paths: readonly string[],
    filesOnly?: boolean,
  ) => { id: string; region: DropRegion } | null;
  clearHover: () => void;
  dropAtCssPoint: (
    point: { x: number; y: number },
    paths: readonly string[],
    filesOnly?: boolean,
  ) => boolean;
  /**
   * Picks what a drop at `point` lands on now, for a caller that has to wait
   * before it knows what was dropped: the page may change under the wait.
   */
  aimAtCssPoint: (point: { x: number; y: number }) => (paths: readonly string[], filesOnly?: boolean) => boolean;
  /** A dialog is what the reader sees at `point`, so nothing behind it may act. */
  blockedAt: (point: { x: number; y: number }) => boolean;
  beginInAppDrag: (
    paths: readonly string[],
    filesOnly?: boolean,
    origin?: Exclude<FileDragOrigin, "native">,
  ) => void;
  currentInAppDrag: () => FileDrag | null;
  endInAppDrag: () => void;
  /** Tells the page that another app's files are over the window, or `null` that they left. */
  setNativeDrag: (paths: readonly string[] | null) => void;
  /** The drag in progress, for surfaces that appear only while there is one. */
  drag: Readable<FileDrag | null>;
}

const MODAL = '[aria-modal="true"], [data-dialog-scrim], [data-modal-backdrop], .gp-scrim';

export function createDropZoneRegistry(options?: {
  /** The topmost element at a point; `null` where there is no page to ask. */
  elementAt?: (point: { x: number; y: number }) => Element | null;
  /** Runs once, when the first zone registers. */
  onFirstZone?: () => void;
}): DropZoneRegistry {
  const targets = new Map<string, DropZoneTarget>();
  const drag = writable<FileDrag | null>(null);
  let hoveredId: string | null = null;
  let hoveredRegion: DropRegion | null = null;
  let hoveredFilesOnly = false;
  let inAppDrag: FileDrag | null = null;
  let onFirstZone = options?.onFirstZone;

  /**
   * Published a task late: surfaces mount on it, and a browser abandons a drag
   * whose page changes while its `dragstart` is still running.
   */
  function publish() {
    setTimeout(() => {
      if (inAppDrag) drag.set(inAppDrag);
    }, 0);
  }

  function resolveHit(
    point: { x: number; y: number },
    paths: readonly string[],
    filesOnly: boolean,
  ): { target: DropZoneTarget; region: DropRegion } | null {
    const top = options?.elementAt?.(point) ?? null;
    let best: { target: DropZoneTarget; region: DropRegion; element: Element | null } | null = null;
    // Later registrations win a tie, and a zone inside another wins over it.
    for (const target of [...targets.values()].reverse()) {
      if (!target.isVisible()) continue;
      const rect = target.getRect();
      if (!rect) continue;
      const element = target.element?.() ?? null;
      if (top && element && !element.contains(top)) continue;
      if (top && target.excludes && top.closest(target.excludes)) continue;
      if (best && !(element && best.element?.contains(element))) continue;
      const allowEdges = target.canSplitEdges ? target.canSplitEdges(paths, filesOnly) : true;
      const region = classifyDropRegion(point, rect, allowEdges);
      if (region) best = { target, region, element };
    }
    return best;
  }

  function clearHover() {
    if (hoveredId !== null) {
      const prev = targets.get(hoveredId);
      hoveredId = null;
      hoveredRegion = null;
      prev?.onHover?.(null, [], false);
    }
  }

  function aimAtCssPoint(point: { x: number; y: number }) {
    // Which zone it is does not depend on the paths; which part of it does.
    const target = resolveHit(point, [], false)?.target ?? null;
    const rect = target?.getRect() ?? null;
    clearHover();
    return (paths: readonly string[], filesOnly = true): boolean => {
      const clean = paths.filter((p) => p.length > 0);
      if (!target || !rect || clean.length === 0 || targets.get(target.id) !== target) return false;
      const region = classifyDropRegion(point, rect, target.canSplitEdges ? target.canSplitEdges(clean, filesOnly) : true);
      return region !== null && target.onDrop(clean, region, filesOnly);
    };
  }

  return {
    drag: { subscribe: drag.subscribe },
    aimAtCssPoint,
    register(target) {
      onFirstZone?.();
      onFirstZone = undefined;
      targets.set(target.id, target);
      return () => {
        if (hoveredId === target.id) {
          hoveredId = null;
          hoveredRegion = null;
        }
        if (targets.get(target.id) === target) {
          targets.delete(target.id);
        }
      };
    },
    hoverCssPoint(point, paths, filesOnly = true) {
      const hit = resolveHit(point, paths, filesOnly);
      if (!hit) {
        clearHover();
        return null;
      }
      if (hoveredId !== hit.target.id) clearHover();
      // What another app drags is learned a moment after it enters, and changes what a drop does.
      if (hoveredId !== hit.target.id || hoveredRegion !== hit.region || hoveredFilesOnly !== filesOnly) {
        hoveredId = hit.target.id;
        hoveredRegion = hit.region;
        hoveredFilesOnly = filesOnly;
        hit.target.onHover?.(hit.region, paths, filesOnly);
      }
      return { id: hit.target.id, region: hit.region };
    },
    clearHover,
    dropAtCssPoint(point, paths, filesOnly = true) {
      return aimAtCssPoint(point)(paths, filesOnly);
    },
    blockedAt(point) {
      return Boolean(options?.elementAt?.(point)?.closest(MODAL));
    },
    beginInAppDrag(paths, filesOnly = true, origin = "files") {
      const clean = paths.filter((p) => p.length > 0);
      inAppDrag = clean.length > 0 ? { paths: clean, filesOnly, origin } : null;
      if (inAppDrag) publish();
      else drag.set(null);
    },
    currentInAppDrag() {
      return inAppDrag;
    },
    endInAppDrag() {
      // Linux tells the page about another app's drag too; that one is the window's to end.
      if (!inAppDrag) return;
      inAppDrag = null;
      drag.set(null);
      clearHover();
    },
    setNativeDrag(paths) {
      // A drag of the page's own outranks what the window reports about it.
      if (inAppDrag) return;
      drag.set(paths && paths.length > 0 ? { paths: [...paths], filesOnly: false, origin: "native" } : null);
    },
  };
}

/**
 * Routes the page's own file drags to the registered zones, so a zone is
 * written once and takes files from Finder, the trees and the dock alike.
 *
 * On the window and in the bubble phase: a surface with handlers of its own (a
 * chat's composer) has already claimed the event by then, and is left alone.
 */
export function routePageFileDrags(win: Window, registry: DropZoneRegistry): () => void {
  const pointOf = (event: DragEvent) => ({ x: event.clientX, y: event.clientY });
  // On Linux the window reports another app's files and the page hears of them
  // as well. What the window highlighted is not this router's to clear.
  let hovering = false;
  const clear = () => {
    if (hovering) registry.clearHover();
    hovering = false;
  };
  const onDragOver = (event: DragEvent) => {
    const dragged = event.defaultPrevented ? null : readFileDrag(event.dataTransfer, registry);
    if (!dragged || !registry.hoverCssPoint(pointOf(event), dragged.paths, dragged.filesOnly)) {
      clear();
      return;
    }
    hovering = true;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
  };
  const onDragLeave = (event: DragEvent) => {
    if (event.relatedTarget === null) clear();
  };
  const onDrop = (event: DragEvent) => {
    const dragged = event.defaultPrevented ? null : readFileDrag(event.dataTransfer, registry);
    if (dragged && registry.dropAtCssPoint(pointOf(event), dragged.paths, dragged.filesOnly)) event.preventDefault();
    clear();
    registry.endInAppDrag();
  };
  const onDragEnd = () => {
    clear();
    registry.endInAppDrag();
  };
  // A surface that takes a drop stops the event, and a source the drop removed
  // sends no `dragend`: either way the drag is over once the handlers have run.
  const onAnyDrop = () => setTimeout(onDragEnd, 0);
  // Where the browser runs the drag itself, a preview's frame would keep the
  // events: app.css makes frames let them through while this is set.
  const stopMarking = registry.drag.subscribe((dragged) => {
    win.document?.documentElement.toggleAttribute("data-file-drag", dragged !== null);
  });
  win.addEventListener("drop", onAnyDrop, true);
  win.addEventListener("dragover", onDragOver);
  win.addEventListener("dragleave", onDragLeave);
  win.addEventListener("drop", onDrop);
  win.addEventListener("dragend", onDragEnd);
  return () => {
    stopMarking();
    win.removeEventListener("drop", onAnyDrop, true);
    win.removeEventListener("dragover", onDragOver);
    win.removeEventListener("dragleave", onDragLeave);
    win.removeEventListener("drop", onDrop);
    win.removeEventListener("dragend", onDragEnd);
  };
}

export const terminalDropZones: DropZoneRegistry = createDropZoneRegistry({
  elementAt: (point) =>
    typeof document === "undefined" ? null : document.elementFromPoint(point.x, point.y),
  onFirstZone: () => {
    if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
      routePageFileDrags(window, terminalDropZones);
    }
  },
});
