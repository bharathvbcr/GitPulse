// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { GraphRenderer, GraphTheme, VisualCommitRow } from "./GraphRenderer";
import type { CrossingEdge } from "../stores/graphStore";
import { themeSignatureOf, type GraphStaticCache } from "./graphCache";
import { resetGraphSurface, syncCanvasBackingStore } from "./gpuContext";

/**
 * Per-frame composition of the commit graph onto the visible canvas.
 *
 * Extracted from CommitTable so the layering contract — background fill,
 * static strip blits, dangling-parent stubs, live emphasis rings — is one
 * owned, unit-testable seam instead of an ordering implicit in component
 * code. The cache bypass path (degenerate graphs, zero-width gutter) falls
 * back to a full render here and nothing else about it changes.
 */

export interface GraphFrameRequest {
  rows: VisualCommitRow[];
  /** Bumped when the row array identity changed (payload, filter, repo). */
  dataVersion: number;
  widthCss: number;
  heightCss: number;
  dpr: number;
  /** Density mode signature ("spacious" / "compact"). */
  densitySignature: string;
  /** Resolved palette; also keys the strip cache via its signature. */
  theme: GraphTheme;
  scrollTop: number;
  startIndex: number;
  endIndex: number;
  selectedCommitId: string | null;
  headCommitId: string | null;
  hoveredCommitId: string | null;
  hoverStrength: number;
  selectionStrength: number;
  /**
   * Author-avatar column. When enabled, avatars are baked into the static
   * strips (and drawn on the bypass path); the live overlay never stamps
   * them. `avatarX` is the column centre in CSS pixels — the caller owns
   * gutter sizing, the composite only forwards.
   */
  showAvatars?: boolean;
  avatarX?: number | null;
  /** Forwarded to the renderer; see RenderOptions.avatarImageFor. */
  avatarImageFor?: (row: VisualCommitRow) => CanvasImageSource | null;
  /** Crossing edges supplied by server-side viewport slicing. */
  crossingEdges?: readonly CrossingEdge[];
  /** Absolute row index corresponding to `rows[0]` (default 0). */
  rowOffset?: number;
  /** Total solved rows in the backend window (defaults to `rowOffset + rows.length`). */
  totalRows?: number;
  /**
   * Optional clip width for the graph gutter when painting a unified
   * full-width canvas (graph lanes + commit row text on one surface).
   */
  graphViewportWidth?: number;
  /** Horizontal pan offset (CSS px) applied to the clipped graph gutter. */
  graphScrollLeft?: number;
  /** Timestamp formatting style ("relative" | "absolute") for cache invalidation. */
  timestampStyle?: string;
  /** Bumped when ref chips or suspect marks change without replacing `rows`. */
  decorationsVersion?: number;
  /**
   * Bypass-path callback to paint static commit rows directly onto the visible
   * canvas when the strip cache does not cover the frame (e.g. `totalRows < 2`).
   */
  paintStaticRowsBypass?: (ctx: CanvasRenderingContext2D) => void;
  /**
   * Per-frame callback to paint dynamic commit-row overlays (selection,
   * multi-selection, hover, focus ring, SHA copy feedback, and skeleton bars)
   * on top of the blitted static strips.
   */
  paintLiveRowOverlay?: (ctx: CanvasRenderingContext2D) => void;
}

/**
 * Paints one frame. Returns true when the static layer covered the request
 * (strips blitted, only emphasis re-stroked); false means a full render ran.
 */
export function paintGraphFrame(
  ctx: CanvasRenderingContext2D,
  canvas: HTMLCanvasElement,
  renderer: GraphRenderer,
  cache: GraphStaticCache,
  req: GraphFrameRequest,
): boolean {
  const { rowHeight } = renderer.getConfig();
  syncCanvasBackingStore(canvas, ctx, req.widthCss, req.heightCss, req.dpr);
  resetGraphSurface(ctx, req.widthCss, req.heightCss, req.theme.background);

  const hasGraphClip =
    req.graphViewportWidth !== undefined &&
    Number.isFinite(req.graphViewportWidth) &&
    req.graphViewportWidth >= 0;
  const graphScrollLeft =
    req.graphScrollLeft !== undefined && Number.isFinite(req.graphScrollLeft)
      ? Math.max(0, Math.round(req.graphScrollLeft))
      : 0;

  // Any changed input drops the strips inside the cache.
  cache.sync(
    {
      dataVersion: req.dataVersion,
      cssWidth: req.widthCss,
      densitySignature: req.densitySignature,
      themeSignature: themeSignatureOf(req.theme),
      dpr: req.dpr,
      backgroundCssColor: req.theme.background,
      showAvatars: req.showAvatars === true,
      timestampStyle: req.timestampStyle,
      graphScrollLeft: hasGraphClip ? graphScrollLeft : undefined,
      graphViewportWidth: hasGraphClip ? Math.round(req.graphViewportWidth!) : undefined,
      decorationsVersion: req.decorationsVersion,
    },
    { rowHeight, totalRows: req.totalRows ?? req.rows.length },
  );

  const staticBlitted = cache.paint(ctx, {
    contentTopCss: req.scrollTop,
    viewportHeightCss: req.heightCss,
  });

  // When compositing a unified full-width canvas, clip graph-lane overlays
  // (stubs, long connectors, emphasis rings, and bypass graph render) to the
  // graph gutter viewport and shift by `-graphScrollLeft` so wide branches pan
  // cleanly without bleeding into commit row text.
  if (hasGraphClip) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, 0, req.graphViewportWidth!, req.heightCss);
    ctx.clip();
    if (graphScrollLeft > 0) {
      ctx.translate(-graphScrollLeft, 0);
    }
  }

  try {
    // Dangling-parent stubs live outside the strip cache on purpose: translucent
    // geometry crossing a strip edge would clip mid-fade and show alpha seams at
    // each tile boundary. Visible stubs are few (bounded by lookback), so
    // drawing them whole on this single surface costs nothing measurable.
    renderer.drawDanglingStubs(
      ctx,
      req.rows,
      req.startIndex,
      req.endIndex,
      req.scrollTop,
      req.heightCss,
      req.rowOffset ?? 0,
      req.theme.appearance,
    );

    // Long connectors are likewise overlay-owned: a span beyond LOOKBACK_ROWS
    // cannot be baked into tiles without its middle landing on no strip seam
    // contract, so when strips covered the frame the overlay supplies those
    // edges whole here (the bypass path below draws everything itself).
    if (staticBlitted) {
      renderer.drawLongConnectors(
        ctx,
        req.rows,
        req.startIndex,
        req.endIndex,
        req.scrollTop,
        req.heightCss,
        {
          theme: req.theme,
          crossingEdges: req.crossingEdges,
          rowOffset: req.rowOffset,
          totalRows: req.totalRows,
        },
      );
    }

    renderer.render(
      ctx,
      req.rows,
      req.startIndex,
      req.endIndex,
      req.scrollTop,
      req.selectedCommitId ?? undefined,
      {
        theme: req.theme,
        headCommitId: req.headCommitId,
        hoveredCommitId: req.hoveredCommitId,
        hoverStrength: req.hoverStrength,
        selectionStrength: req.selectionStrength,
        viewportHeight: req.heightCss,
        emphasisOnly: staticBlitted,
        showAvatars: req.showAvatars === true,
        avatarX: req.showAvatars ? (req.avatarX ?? null) : null,
        avatarImageFor: req.avatarImageFor,
        crossingEdges: req.crossingEdges,
        rowOffset: req.rowOffset,
        totalRows: req.totalRows,
      },
    );
  } finally {
    if (hasGraphClip) {
      ctx.restore();
    }
  }

  if (!staticBlitted && req.paintStaticRowsBypass) {
    req.paintStaticRowsBypass(ctx);
  }

  if (req.paintLiveRowOverlay) {
    req.paintLiveRowOverlay(ctx);
  }

  return staticBlitted;
}
