import { describe, expect, it } from "bun:test";
import {
  DEFAULT_CODE_GRAPH_THEME,
  DEFAULT_HALO_MAX_LABELS,
  GLOBE_LABEL_MIN_DEPTH,
  paintCodeGraph,
  type CodeGraphGlobeFrame,
  type CodeGraphPaintRequest,
  type ScreenLabelRect,
} from "../src/codeGraphRenderer";
import { buildCodeGraphModel } from "../src/graphPayload";
import type { ProjectedPoint } from "../src/globeLayout";

interface RecordedLabel {
  text: string;
  box: ScreenLabelRect;
  priority: boolean;
}

interface RecordedStroke {
  strokeStyle: string;
  globalAlpha: number;
  lineWidth: number;
  segments: Array<{ x1: number; y1: number; x2: number; y2: number }>;
}

/**
 * Minimal CanvasRenderingContext2D stub that tracks the active pan/scale
 * transform and records every label plate + text and every stroked line batch.
 */
function createRecordingContext() {
  let tx = 0;
  let ty = 0;
  let sx = 1;
  let sy = 1;
  const stack: Array<{
    tx: number;
    ty: number;
    sx: number;
    sy: number;
    globalAlpha: number;
    strokeStyle: string;
    fillStyle: string;
    lineWidth: number;
    font: string;
  }> = [];

  let pathSegments: Array<{ x1: number; y1: number; x2: number; y2: number }> = [];
  let penX = 0;
  let penY = 0;
  let lastRect: ScreenLabelRect | null = null;

  const labels: RecordedLabel[] = [];
  const strokes: RecordedStroke[] = [];

  const ctx = {
    fillStyle: "",
    strokeStyle: "",
    globalAlpha: 1,
    lineWidth: 1,
    font: "",
    textAlign: "start",
    textBaseline: "alphabetic",
    save() {
      stack.push({
        tx,
        ty,
        sx,
        sy,
        globalAlpha: ctx.globalAlpha,
        strokeStyle: ctx.strokeStyle,
        fillStyle: ctx.fillStyle,
        lineWidth: ctx.lineWidth,
        font: ctx.font,
      });
    },
    restore() {
      const prev = stack.pop();
      if (!prev) return;
      tx = prev.tx;
      ty = prev.ty;
      sx = prev.sx;
      sy = prev.sy;
      ctx.globalAlpha = prev.globalAlpha;
      ctx.strokeStyle = prev.strokeStyle;
      ctx.fillStyle = prev.fillStyle;
      ctx.lineWidth = prev.lineWidth;
      ctx.font = prev.font;
    },
    translate(x: number, y: number) {
      tx += x * sx;
      ty += y * sy;
    },
    scale(x: number, y: number) {
      sx *= x;
      sy *= y;
    },
    clearRect() {},
    fillRect(x: number, y: number, w: number, h: number) {
      lastRect = {
        x: x * sx + tx,
        y: y * sy + ty,
        w: w * sx,
        h: h * sy,
      };
    },
    fillText(text: string) {
      if (lastRect) {
        labels.push({
          text,
          box: lastRect,
          priority: ctx.font.startsWith("600 "),
        });
        lastRect = null;
      }
    },
    beginPath() {
      pathSegments = [];
    },
    moveTo(x: number, y: number) {
      penX = x * sx + tx;
      penY = y * sy + ty;
    },
    lineTo(x: number, y: number) {
      const nx = x * sx + tx;
      const ny = y * sy + ty;
      pathSegments.push({ x1: penX, y1: penY, x2: nx, y2: ny });
      penX = nx;
      penY = ny;
    },
    arc() {},
    fill() {},
    stroke() {
      if (pathSegments.length > 0) {
        strokes.push({
          strokeStyle: ctx.strokeStyle,
          globalAlpha: ctx.globalAlpha,
          lineWidth: ctx.lineWidth,
          segments: pathSegments,
        });
      }
    },
  };

  const leaderSegments = () =>
    strokes
      .filter(
        (s) =>
          s.strokeStyle === DEFAULT_CODE_GRAPH_THEME.linkMuted &&
          Math.abs(s.globalAlpha - 0.55) < 1e-6,
      )
      .flatMap((s) => s.segments);

  return {
    ctx: ctx as unknown as CanvasRenderingContext2D,
    labels,
    strokes,
    leaderSegments,
  };
}

function countOverlaps(boxes: readonly ScreenLabelRect[]): number {
  let overlaps = 0;
  for (let i = 0; i < boxes.length; i++) {
    const a = boxes[i];
    for (let j = i + 1; j < boxes.length; j++) {
      const b = boxes[j];
      if (
        a.x < b.x + b.w - 1e-6 &&
        a.x + a.w > b.x + 1e-6 &&
        a.y < b.y + b.h - 1e-6 &&
        a.y + a.h > b.y + 1e-6
      ) {
        overlaps++;
      }
    }
  }
  return overlaps;
}

/** Build a dense hub graph with `callerCount` callers tightly packed around the hub. */
function makeDenseHubModel(callerCount: number, communityName = "src/core") {
  const nodes: Array<{
    id: string;
    name: string;
    path: string;
    kind: string;
    community: string;
    degree: number;
    x: number;
    y: number;
  }> = [
    {
      id: "hub",
      name: "dispatchCore",
      path: `${communityName}/dispatch.ts`,
      kind: "function",
      community: communityName,
      degree: callerCount + 10,
      x: 400,
      y: 280,
    },
  ];
  const links: Array<{ source: string; target: string; kind: string }> = [];
  for (let i = 0; i < callerCount; i++) {
    const angle = (i / callerCount) * Math.PI * 2;
    const ring = 12 + (i % 4) * 9;
    nodes.push({
      id: `caller-${i}`,
      name: `handleRequest_${i}`,
      path: `src/handlers/h${i}.ts`,
      kind: "function",
      community: communityName,
      degree: 2 + (i % 7),
      x: 400 + Math.cos(angle) * ring,
      y: 280 + Math.sin(angle) * ring,
    });
    links.push({ source: `caller-${i}`, target: "hub", kind: "call" });
  }
  // Add a second community with bounds so community captions are exercised too.
  for (let i = 0; i < 6; i++) {
    nodes.push({
      id: `peer-${i}`,
      name: `peerFn_${i}`,
      path: `src/other/p${i}.ts`,
      kind: "function",
      community: "src/other",
      degree: 1,
      x: 440 + i * 8,
      y: 220 + (i % 2) * 8,
    });
  }
  const model = buildCodeGraphModel({ nodes, links });
  // Ensure community bounds are populated for caption collision testing.
  for (const group of model.communities) {
    if (!group.bounds) {
      group.bounds =
        group.name === communityName
          ? { x: 400, y: 280, radius: 42 }
          : { x: 460, y: 224, radius: 34 };
    }
  }
  return model;
}

describe("callout halo labeler parity", () => {
  it("keeps zero bounding-box overlaps across local labels, callout halo labels, and community captions", () => {
    const model = makeDenseHubModel(50);
    const widthCss = 1280;
    const heightCss = 800;
    const scale = 1.5;
    const hub = model.nodes.find((n) => n.id === "hub")!;
    const req: CodeGraphPaintRequest = {
      model,
      widthCss,
      heightCss,
      panX: widthCss / 2 - hub.x * scale,
      panY: heightCss / 2 - hub.y * scale,
      scale,
      selectedId: "hub",
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
    };
    const rec = createRecordingContext();
    paintCodeGraph(rec.ctx, req);

    expect(rec.labels.length).toBeGreaterThan(25);
    expect(rec.leaderSegments().length).toBeGreaterThan(0);
    expect(countOverlaps(rec.labels.map((l) => l.box))).toBe(0);
    // Every callout label stays within viewport bounds.
    for (const lbl of rec.labels) {
      if (lbl.text.includes(" · ")) continue;
      expect(lbl.box.x).toBeGreaterThanOrEqual(0);
      expect(lbl.box.y).toBeGreaterThanOrEqual(0);
      expect(lbl.box.x + lbl.box.w).toBeLessThanOrEqual(widthCss);
      expect(lbl.box.y + lbl.box.h).toBeLessThanOrEqual(heightCss);
    }
  });

  it("always gives priority labels to both selectedId and hoveredId with zero overlap", () => {
    const model = makeDenseHubModel(40);
    const widthCss = 1280;
    const heightCss = 800;
    const scale = 1.5;
    const hub = model.nodes.find((n) => n.id === "hub")!;
    const rec = createRecordingContext();
    paintCodeGraph(rec.ctx, {
      model,
      widthCss,
      heightCss,
      panX: widthCss / 2 - hub.x * scale,
      panY: heightCss / 2 - hub.y * scale,
      scale,
      selectedId: "hub",
      hoveredId: "caller-0",
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
    });

    const priorityTexts = rec.labels.filter((l) => l.priority).map((l) => l.text);
    expect(priorityTexts).toContain("dispatchCore");
    expect(priorityTexts).toContain("handleRequest_0");
    expect(countOverlaps(rec.labels.map((l) => l.box))).toBe(0);
  });

  it("renders no leader lines when selectedId is null (overview or hover-only)", () => {
    const model = makeDenseHubModel(45);
    const widthCss = 1280;
    const heightCss = 800;
    const scale = 1.5;
    const hub = model.nodes.find((n) => n.id === "hub")!;

    const overviewRec = createRecordingContext();
    paintCodeGraph(overviewRec.ctx, {
      model,
      widthCss,
      heightCss,
      panX: widthCss / 2 - hub.x * scale,
      panY: heightCss / 2 - hub.y * scale,
      scale,
      selectedId: null,
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
    });
    expect(overviewRec.leaderSegments().length).toBe(0);
    expect(countOverlaps(overviewRec.labels.map((l) => l.box))).toBe(0);

    const hoverRec = createRecordingContext();
    paintCodeGraph(hoverRec.ctx, {
      model,
      widthCss,
      heightCss,
      panX: widthCss / 2 - hub.x * scale,
      panY: heightCss / 2 - hub.y * scale,
      scale,
      selectedId: null,
      hoveredId: "hub",
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
    });
    expect(hoverRec.leaderSegments().length).toBe(0);
    expect(hoverRec.labels.some((l) => l.text === "dispatchCore" && l.priority)).toBe(true);
    expect(countOverlaps(hoverRec.labels.map((l) => l.box))).toBe(0);
  });

  it("skips halo placement when the focused node itself is off-screen", () => {
    const model = makeDenseHubModel(40);
    const rec = createRecordingContext();
    paintCodeGraph(rec.ctx, {
      model,
      widthCss: 1280,
      heightCss: 800,
      panX: -5000,
      panY: -5000,
      scale: 1.5,
      selectedId: "hub",
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
    });
    expect(rec.leaderSegments().length).toBe(0);
  });

  it("suppresses both local labels and callout halo entries for globe nodes with depth <= GLOBE_LABEL_MIN_DEPTH", () => {
    const model = makeDenseHubModel(36);
    const widthCss = 1280;
    const heightCss = 800;
    const projection: ProjectedPoint[] = model.nodes.map((node, i) => {
      if (node.id === "hub") {
        return { x: 640, y: 400, depth: 0.95, front: true };
      }
      // Put half of the callers on or behind the limb (depth <= 0.3).
      const isLimbOrBack = node.id.startsWith("caller-") && i % 2 === 0;
      const angle = (i / model.nodes.length) * Math.PI * 2;
      return {
        x: 640 + Math.cos(angle) * (14 + (i % 3) * 10),
        y: 400 + Math.sin(angle) * (14 + (i % 3) * 10),
        depth: isLimbOrBack ? GLOBE_LABEL_MIN_DEPTH : 0.85,
        front: !isLimbOrBack,
      };
    });
    const globe: CodeGraphGlobeFrame = {
      projection,
      cx: 640,
      cy: 400,
      radius: 300,
    };

    const rec = createRecordingContext();
    paintCodeGraph(rec.ctx, {
      model,
      widthCss,
      heightCss,
      panX: 0,
      panY: 0,
      scale: 1,
      selectedId: "hub",
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
      globe,
    });

    const drawnTexts = new Set(rec.labels.map((l) => l.text));
    for (let i = 0; i < model.nodes.length; i++) {
      if (projection[i].depth <= GLOBE_LABEL_MIN_DEPTH) {
        expect(drawnTexts.has(model.nodes[i].label)).toBe(false);
      }
    }
    expect(drawnTexts.has("dispatchCore")).toBe(true);
    expect(rec.leaderSegments().length).toBeGreaterThan(0);
    expect(countOverlaps(rec.labels.map((l) => l.box))).toBe(0);
  });

  it("preserves disambiguated labels from labelDisambiguation.ts unchanged", () => {
    const nodes = [
      { id: "hub", name: "init", path: "src/core/init.ts", kind: "function", community: "core", degree: 40, x: 400, y: 280 },
      { id: "c1", name: "parse", path: "src/alpha/parse.ts", kind: "function", community: "core", degree: 5, x: 405, y: 282 },
      { id: "c2", name: "parse", path: "src/beta/parse.ts", kind: "function", community: "core", degree: 5, x: 406, y: 283 },
      { id: "c3", name: "parse", path: "src/gamma/parse.ts", kind: "function", community: "core", degree: 5, x: 404, y: 284 },
    ];
    // Pack extra callers around the hub so at least one disambiguated `parse` spills to the halo.
    const links = [
      { source: "c1", target: "hub", kind: "call" },
      { source: "c2", target: "hub", kind: "call" },
      { source: "c3", target: "hub", kind: "call" },
    ];
    for (let i = 0; i < 24; i++) {
      nodes.push({
        id: `filler-${i}`,
        name: `filler_${i}`,
        path: `src/fill/f${i}.ts`,
        kind: "function",
        community: "core",
        degree: 20,
        x: 400 + Math.cos((i / 24) * Math.PI * 2) * 8,
        y: 280 + Math.sin((i / 24) * Math.PI * 2) * 8,
      });
      links.push({ source: `filler-${i}`, target: "hub", kind: "call" });
    }
    const model = buildCodeGraphModel({ nodes, links });
    const disambiguated = ["c1", "c2", "c3"].map((id) => model.nodes.find((n) => n.id === id)!.label);
    expect(disambiguated).toEqual(["alpha/parse.ts/parse", "beta/parse.ts/parse", "gamma/parse.ts/parse"]);

    const hub = model.nodes.find((n) => n.id === "hub")!;
    const rec = createRecordingContext();
    paintCodeGraph(rec.ctx, {
      model,
      widthCss: 1280,
      heightCss: 800,
      panX: 640 - hub.x * 1.5,
      panY: 400 - hub.y * 1.5,
      scale: 1.5,
      selectedId: "hub",
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
    });

    const drawn = new Set(rec.labels.map((l) => l.text));
    for (const expected of disambiguated) {
      expect(drawn.has(expected)).toBe(true);
    }
    expect(countOverlaps(rec.labels.map((l) => l.box))).toBe(0);
  });

  it("enforces the default 36-label visual clutter cap on the callout halo", () => {
    const model = makeDenseHubModel(110);
    const hub = model.nodes.find((n) => n.id === "hub")!;
    const rec = createRecordingContext();
    paintCodeGraph(rec.ctx, {
      model,
      widthCss: 1280,
      heightCss: 800,
      panX: 640 - hub.x * 1.5,
      panY: 400 - hub.y * 1.5,
      scale: 1.5,
      selectedId: "hub",
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
    });

    expect(rec.leaderSegments().length).toBeLessThanOrEqual(DEFAULT_HALO_MAX_LABELS);
    expect(rec.leaderSegments().length).toBeGreaterThan(20);
    expect(countOverlaps(rec.labels.map((l) => l.box))).toBe(0);
  });
});
