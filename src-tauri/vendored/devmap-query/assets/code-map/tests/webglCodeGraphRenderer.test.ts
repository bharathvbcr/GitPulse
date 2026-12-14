import { describe, expect, it } from "bun:test";
import {
  DEFAULT_CODE_GRAPH_THEME,
  hitTestCodeGraph,
  paintCodeGraph,
  type CodeGraphGlobeFrame,
  type CodeGraphPaintRequest,
} from "../src/codeGraphRenderer";
import { buildCodeGraphModel } from "../src/graphPayload";
import { layoutOnSphere, projectOrthographic } from "../src/globeLayout";
import {
  WEBGL_EDGE_BYTES_PER_INSTANCE,
  WEBGL_NODE_BYTES_PER_INSTANCE,
  createCodeGraphRenderer,
  detectSoftwareWebGL,
  paintCodeGraphBatched,
  paintCodeGraphOverlay,
  parseCssColor,
} from "../src/webglCodeGraphRenderer";

function createMock2dContext() {
  const calls: string[] = [];
  const texts: string[] = [];
  const ctx = {
    globalAlpha: 1,
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 1,
    font: "",
    textAlign: "left",
    textBaseline: "alphabetic",
    setTransform: () => calls.push("setTransform"),
    save: () => calls.push("save"),
    restore: () => calls.push("restore"),
    clearRect: () => calls.push("clearRect"),
    fillRect: () => calls.push("fillRect"),
    beginPath: () => calls.push("beginPath"),
    moveTo: () => calls.push("moveTo"),
    lineTo: () => calls.push("lineTo"),
    arc: () => calls.push("arc"),
    fill: () => calls.push("fill"),
    stroke: () => calls.push("stroke"),
    fillText: (text: string) => {
      calls.push("fillText");
      texts.push(text);
    },
    translate: () => calls.push("translate"),
    scale: () => calls.push("scale"),
  } as unknown as CanvasRenderingContext2D;
  return { ctx, calls, texts };
}

function createMockWebGL2(rendererName = "ANGLE (Apple, Apple M2 Max, OpenGL 4.1)", vendorName = "Google Inc. (Apple)") {
  let nextId = 1;
  let lost = false;
  const createdBuffers = new Set<number>();
  const deletedBuffers = new Set<number>();
  const createdVaos = new Set<number>();
  const deletedVaos = new Set<number>();
  const createdPrograms = new Set<number>();
  const deletedPrograms = new Set<number>();
  let bufferDataCalls = 0;
  let bufferSubDataCalls = 0;
  let drawInstancedCalls = 0;
  const UNMASKED_VENDOR_WEBGL = 0x9245;
  const UNMASKED_RENDERER_WEBGL = 0x9246;

  const gl = {
    canvas: { width: 800, height: 600 },
    VERTEX_SHADER: 0x8b31,
    FRAGMENT_SHADER: 0x8b30,
    COMPILE_STATUS: 0x8b81,
    LINK_STATUS: 0x8b82,
    ARRAY_BUFFER: 0x8892,
    STATIC_DRAW: 0x88e4,
    DYNAMIC_DRAW: 0x88e8,
    FLOAT: 0x1406,
    UNSIGNED_BYTE: 0x1401,
    DEPTH_TEST: 0x0b71,
    BLEND: 0x0be2,
    ONE: 1,
    ONE_MINUS_SRC_ALPHA: 0x0303,
    COLOR_BUFFER_BIT: 0x4000,
    TRIANGLE_STRIP: 0x0005,
    LINES: 0x0001,
    RENDERER: 0x1f01,
    VENDOR: 0x1f00,
    isContextLost: () => lost,
    setLost: (v: boolean) => { lost = v; },
    getExtension: (name: string) =>
      name === "WEBGL_debug_renderer_info"
        ? { UNMASKED_VENDOR_WEBGL, UNMASKED_RENDERER_WEBGL }
        : null,
    getParameter: (param: number) => {
      if (param === UNMASKED_RENDERER_WEBGL || param === 0x1f01) return rendererName;
      if (param === UNMASKED_VENDOR_WEBGL || param === 0x1f00) return vendorName;
      return "";
    },
    createShader: () => ({ id: nextId++ }),
    shaderSource: () => {},
    compileShader: () => {},
    getShaderParameter: () => true,
    deleteShader: () => {},
    createProgram: () => {
      const id = nextId++;
      createdPrograms.add(id);
      return { id };
    },
    attachShader: () => {},
    linkProgram: () => {},
    getProgramParameter: () => true,
    deleteProgram: (p: { id: number } | null) => {
      if (p) deletedPrograms.add(p.id);
    },
    getUniformLocation: (_p: unknown, name: string) => ({ name }),
    createBuffer: () => {
      const id = nextId++;
      createdBuffers.add(id);
      return { id };
    },
    deleteBuffer: (b: { id: number } | null) => {
      if (b) deletedBuffers.add(b.id);
    },
    createVertexArray: () => {
      const id = nextId++;
      createdVaos.add(id);
      return { id };
    },
    deleteVertexArray: (v: { id: number } | null) => {
      if (v) deletedVaos.add(v.id);
    },
    bindVertexArray: () => {},
    bindBuffer: () => {},
    enableVertexAttribArray: () => {},
    vertexAttribPointer: () => {},
    vertexAttribDivisor: () => {},
    bufferData: () => { bufferDataCalls++; },
    bufferSubData: () => { bufferSubDataCalls++; },
    disable: () => {},
    enable: () => {},
    blendFunc: () => {},
    viewport: () => {},
    clearColor: () => {},
    clear: () => {},
    useProgram: () => {},
    uniform1f: () => {},
    uniform2f: () => {},
    uniform4f: () => {},
    drawArraysInstanced: () => { drawInstancedCalls++; },
  } as unknown as WebGL2RenderingContext & { setLost: (v: boolean) => void };

  return {
    gl,
    createdBuffers,
    deletedBuffers,
    createdVaos,
    deletedVaos,
    createdPrograms,
    deletedPrograms,
    counts: () => ({ bufferDataCalls, bufferSubDataCalls, drawInstancedCalls }),
  };
}

function createMockCanvas(ctx2d: CanvasRenderingContext2D | null, gl: WebGL2RenderingContext | null) {
  return {
    width: 0,
    height: 0,
    style: { width: "", height: "", visibility: "" },
    getContext: (kind: string) => {
      if (kind === "2d") return ctx2d;
      if (kind === "webgl2") return gl;
      return null;
    },
  } as unknown as HTMLCanvasElement;
}

function makeSampleModel() {
  return buildCodeGraphModel({
    level: "symbol",
    nodes: [
      { id: "src/a.ts::alpha", name: "alpha", kind: "function", path: "src/a.ts", language: "typescript", community: "core", x: 100, y: 120, degree: 6, flags: [{ flag: "entry" }] },
      { id: "src/b.ts::beta", name: "beta", kind: "function", path: "src/b.ts", language: "typescript", community: "core", x: 240, y: 120, degree: 4 },
      { id: "src/c.rs::gamma", name: "gamma", kind: "function", path: "src/c.rs", language: "rust", community: "engine", x: 380, y: 200, degree: 2, flags: [{ flag: "dead" }] },
      { id: "src/d.py::delta", name: "delta", kind: "function", path: "src/d.py", language: "python", community: "engine", x: 460, y: 260, degree: 1 },
    ],
    links: [
      { source: "src/a.ts::alpha", target: "src/b.ts::beta", kind: "calls" },
      { source: "src/b.ts::beta", target: "src/c.rs::gamma", kind: "calls" },
      { source: "src/c.rs::gamma", target: "src/d.py::delta", kind: "neighbor" },
    ],
  });
}

describe("parseCssColor", () => {
  it("parses short/long hex and rgb/rgba syntax into normalized RGBA", () => {
    expect(parseCssColor("#f08")).toEqual([1, 0, 0x88 / 255, 1]);
    expect(parseCssColor("#3d8bfd")).toEqual([0x3d / 255, 0x8b / 255, 0xfd / 255, 1]);
    expect(parseCssColor("#3d8bfd80")[3]).toBeCloseTo(0x80 / 255, 4);
    expect(parseCssColor("rgba(120, 140, 170, 0.45)")).toEqual([120 / 255, 140 / 255, 170 / 255, 0.45]);
    expect(parseCssColor("rgb(51 102 153 / 50%)")).toEqual([51 / 255, 102 / 255, 153 / 255, 0.5]);
  });
});

describe("detectSoftwareWebGL", () => {
  it("identifies SwiftShader, llvmpipe, and Basic Render Driver as software renderers", () => {
    for (const name of [
      "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)",
      "llvmpipe (LLVM 15.0.7, 256 bits)",
      "Microsoft Basic Render Driver",
      "Mesa Offscreen",
    ]) {
      const mock = createMockWebGL2(name, "Google Inc.");
      expect(detectSoftwareWebGL(mock.gl).software).toBe(true);
    }
  });

  it("identifies hardware GPUs as non-software", () => {
    for (const [renderer, vendor] of [
      ["ANGLE (Apple, Apple M2 Max, OpenGL 4.1)", "Google Inc. (Apple)"],
      ["ANGLE (NVIDIA, NVIDIA GeForce RTX 4090 Direct3D11)", "Google Inc. (NVIDIA)"],
      ["AMD Radeon RX 7900 XTX", "AMD"],
    ]) {
      const mock = createMockWebGL2(renderer, vendor);
      expect(detectSoftwareWebGL(mock.gl).software).toBe(false);
    }
  });
});

describe("GPU memory budget", () => {
  it("stays under 48 B/node, 24 B/edge, and 12 MB at 100k nodes + 150k edges", () => {
    expect(WEBGL_NODE_BYTES_PER_INSTANCE).toBeLessThanOrEqual(48);
    expect(WEBGL_EDGE_BYTES_PER_INSTANCE).toBeLessThanOrEqual(24);
    const total100k = 100_000 * WEBGL_NODE_BYTES_PER_INSTANCE + 150_000 * WEBGL_EDGE_BYTES_PER_INSTANCE;
    expect(total100k).toBeLessThan(12 * 1024 * 1024);
  });
});

describe("createCodeGraphRenderer selection, uploads, context loss, and cleanup", () => {
  it("routes SwiftShader software GL automatically to batched 2D", () => {
    const model = makeSampleModel();
    const { ctx } = createMock2dContext();
    const sw = createMockWebGL2("ANGLE (Google, SwiftShader Device)", "Google Inc.");
    const glCanvas = createMockCanvas(null, sw.gl);
    const overlayCanvas = createMockCanvas(ctx, null);

    const renderer = createCodeGraphRenderer({ glCanvas, overlayCanvas, webglNodeThreshold: 1 });
    renderer.paint({
      model, widthCss: 800, heightCss: 600, panX: 0, panY: 0, scale: 1,
      selectedId: null, hoveredId: null, theme: DEFAULT_CODE_GRAPH_THEME,
    });

    expect(renderer.getBackend()).toBe("2d");
    expect(renderer.isSoftwareWebGL()).toBe(true);
    expect(sw.createdPrograms.size).toBe(0);
    renderer.destroy();
  });

  it("keeps static geometry fixed across flat pan/zoom, updates state on filter/selection, and cleans up all GPU resources", () => {
    const model = makeSampleModel();
    const { ctx } = createMock2dContext();
    const hw = createMockWebGL2();
    const glCanvas = createMockCanvas(null, hw.gl);
    const overlayCanvas = createMockCanvas(ctx, null);

    const renderer = createCodeGraphRenderer({ glCanvas, overlayCanvas, webglNodeThreshold: 2 });
    const baseReq: CodeGraphPaintRequest = {
      model, widthCss: 800, heightCss: 600, panX: 0, panY: 0, scale: 1,
      selectedId: null, hoveredId: null, theme: DEFAULT_CODE_GRAPH_THEME,
    };

    // Frame 1: uploads geometry + state
    renderer.paint(baseReq);
    expect(renderer.getBackend()).toBe("webgl2");
    expect(renderer.getStats().geometryUploads).toBe(1);
    expect(renderer.getStats().stateUploads).toBe(1);
    expect(renderer.getStats().gpuBytes).toBe(
      model.nodes.length * WEBGL_NODE_BYTES_PER_INSTANCE + model.links.length * WEBGL_EDGE_BYTES_PER_INSTANCE,
    );

    // 25 flat pan & zoom frames: 0 geometry uploads, 0 state uploads!
    for (let f = 1; f <= 25; f++) {
      renderer.paint({ ...baseReq, panX: f * 5, panY: f * 3, scale: 1 + f * 0.02 });
    }
    expect(renderer.getStats().geometryUploads).toBe(1);
    expect(renderer.getStats().stateUploads).toBe(1);

    // Selection/filter change: state upload only, NO geometry rebuild
    renderer.paint({ ...baseReq, selectedId: "src/a.ts::alpha", visibleIds: new Set(["src/a.ts::alpha", "src/b.ts::beta"]) });
    expect(renderer.getStats().geometryUploads).toBe(1);
    expect(renderer.getStats().stateUploads).toBe(2);

    // Globe rotation: streams positions via bufferSubData
    const unit = layoutOnSphere(model);
    const beforeSub = hw.counts().bufferSubDataCalls;
    const globe: CodeGraphGlobeFrame = {
      projection: projectOrthographic(unit, { yaw: 0.4, pitch: 0.1, zoom: 1, cx: 400, cy: 300, radius: 220 }),
      cx: 400, cy: 300, radius: 220,
    };
    renderer.paint({ ...baseReq, globe });
    expect(hw.counts().bufferSubDataCalls).toBeGreaterThan(beforeSub);

    // Simulated webglcontextlost -> immediate fallback to 2D
    hw.gl.setLost(true);
    renderer.handleContextLost();
    expect(renderer.getBackend()).toBe("2d");
    renderer.paint(baseReq);
    expect(renderer.getBackend()).toBe("2d");

    // Simulated webglcontextrestored -> recovers WebGL2 cleanly
    hw.gl.setLost(false);
    renderer.handleContextRestored();
    renderer.paint(baseReq);
    expect(renderer.getBackend()).toBe("webgl2");

    // destroy() frees every created buffer, VAO, and program
    renderer.destroy();
    expect(hw.deletedBuffers.size).toBe(hw.createdBuffers.size);
    expect(hw.deletedVaos.size).toBe(hw.createdVaos.size);
    expect(hw.deletedPrograms.size).toBe(hw.createdPrograms.size);
    expect(hw.createdBuffers.size).toBeGreaterThan(0);
    expect(hw.createdVaos.size).toBeGreaterThan(0);
    expect(hw.createdPrograms.size).toBeGreaterThan(0);
  });
});

describe("Parity between paintCodeGraph and batched 2D / overlay", () => {
  it("produces identical labels and hit-test coordinates across filters, community, trace, and globe modes", () => {
    const model = makeSampleModel();
    const visibleIds = new Set(["src/a.ts::alpha", "src/b.ts::beta", "src/c.rs::gamma"]);
    const traceIds = new Set(["src/a.ts::alpha", "src/b.ts::beta"]);
    const traceEdges = new Set([0]);

    const flatReq: CodeGraphPaintRequest = {
      model, widthCss: 800, heightCss: 600, panX: 20, panY: 15, scale: 1.2,
      selectedId: "src/a.ts::alpha", hoveredId: "src/b.ts::beta",
      visibleIds, traceIds, traceEdges, activeCommunity: "core",
      theme: DEFAULT_CODE_GRAPH_THEME, showLabels: true,
    };

    const ref2d = createMock2dContext();
    const batched2d = createMock2dContext();
    const overlay2d = createMock2dContext();

    paintCodeGraph(ref2d.ctx, flatReq);
    paintCodeGraphBatched(batched2d.ctx, flatReq);
    paintCodeGraphOverlay(overlay2d.ctx, flatReq, true, undefined, true);

    expect(batched2d.texts).toEqual(ref2d.texts);
    expect(overlay2d.texts).toEqual(ref2d.texts);

    // Hit-test parity: hidden node delta is unpickable, visible alpha is pickable
    const ax = model.nodes[0].x * 1.2 + 20;
    const ay = model.nodes[0].y * 1.2 + 15;
    expect(hitTestCodeGraph(model, ax, ay, 20, 15, 1.2, visibleIds)?.id).toBe("src/a.ts::alpha");
    const dx = model.nodes[3].x * 1.2 + 20;
    const dy = model.nodes[3].y * 1.2 + 15;
    expect(hitTestCodeGraph(model, dx, dy, 20, 15, 1.2, visibleIds)).toBeNull();

    // Globe mode parity
    const unit = layoutOnSphere(model);
    const globe: CodeGraphGlobeFrame = {
      projection: projectOrthographic(unit, { yaw: 0.2, pitch: -0.1, zoom: 1, cx: 400, cy: 300, radius: 220 }),
      cx: 400, cy: 300, radius: 220,
    };
    const globeReq: CodeGraphPaintRequest = { ...flatReq, globe };
    const refGlobe = createMock2dContext();
    const batchedGlobe = createMock2dContext();
    const overlayGlobe = createMock2dContext();
    paintCodeGraph(refGlobe.ctx, globeReq);
    paintCodeGraphBatched(batchedGlobe.ctx, globeReq);
    paintCodeGraphOverlay(overlayGlobe.ctx, globeReq, true, undefined, true);
    expect(batchedGlobe.texts).toEqual(refGlobe.texts);
    expect(overlayGlobe.texts).toEqual(refGlobe.texts);
  });
});
