/**
 * Self-contained inline Blob Web Worker core for hierarchical supernode layout,
 * numeric-key link deduplication, full-graph search, and full-graph tracing.
 *
 * CRITICAL: This module intentionally has ZERO runtime imports (only `import type`).
 * `graphWorkerBootstrap` is serialized via `Function.prototype.toString()` into an
 * in-memory `Blob` URL, so everything it calls must live lexically inside it.
 * Never emit forbidden inline-HTML or network tokens inside this file.
 */

import type { GraphCommunity } from "./graphPayload";
import type { GraphVizCounts, GraphVizLink, GraphVizNode, GraphVizNodeFlag } from "./types";

export const SUPERNODE_ID_PREFIX = "__supernode__:";

export interface WorkerScopeLike {
  onmessage: ((event: { data: WorkerRequest }) => void) | null;
  postMessage(message: WorkerResponse, transfer?: Transferable[]): void;
}

export interface WorkerLoadOptions {
  width?: number;
  height?: number;
  collapseThreshold?: number;
  includeSphere?: boolean;
}

export interface WorkerSearchFilters {
  query?: string;
  community?: string | null;
  language?: string | null;
  hideTests?: boolean;
  hideGenerated?: boolean;
  hideNotes?: boolean;
  connectedOnly?: boolean;
  requiredFlags?: string[];
  limit?: number;
  offset?: number;
}

export type WorkerTraceDirection = "outgoing" | "incoming" | "both";

export interface WorkerLoadBeginMeta {
  level?: unknown;
  counts?: unknown;
  communities?: unknown;
  generation_id?: unknown;
  meta?: unknown;
  nodeCount: number;
  linkCount: number;
  validShape: boolean;
  isNullPayload: boolean;
}

export type WorkerRequest =
  | { id: number; type: "load"; payload: unknown; options?: WorkerLoadOptions }
  | { id: number; type: "loadRawJson"; json: string | ArrayBuffer; options?: WorkerLoadOptions }
  | { id: number; type: "loadBegin"; meta: WorkerLoadBeginMeta; options?: WorkerLoadOptions }
  | { id: number; type: "loadNodesChunk"; nodes: unknown[] }
  | { id: number; type: "loadLinksChunk"; links: unknown[] }
  | { id: number; type: "loadCommit" }
  | { id: number; type: "toggleCommunity"; community: string; includeSphere?: boolean }
  | { id: number; type: "setCommunityExpanded"; community: string; expanded: boolean; includeSphere?: boolean }
  | { id: number; type: "expandForNode"; nodeId: string; includeSphere?: boolean }
  | { id: number; type: "setSphereEnabled"; enabled: boolean }
  | { id: number; type: "search"; filters: WorkerSearchFilters }
  | { id: number; type: "trace"; nodeId: string; direction: WorkerTraceDirection; depth: number };

export interface WorkerNodeMetaRow {
  id: string;
  name: string;
  label: string;
  kind?: string;
  path?: string;
  area?: string;
  community?: string;
  language?: string;
  lang?: string;
  line?: number;
  degree?: number;
  val?: number;
  file_count?: number;
  summary?: string;
  entry?: boolean;
  boundary_hub?: boolean;
  boundary_count?: number;
  documentation?: boolean;
  flags?: GraphVizNodeFlag[];
  supernode?: boolean;
  memberCount?: number;
  expanded?: boolean;
}

export interface WorkerLinkMetaRow {
  kind?: string;
  confidence?: number | null;
  resolution?: string;
  label?: string;
}

export interface WorkerCommunityMeta {
  name: string;
  label: string;
  count: number;
  shown: number;
  colorIndex: number;
  expanded: boolean;
  hasBounds: boolean;
}

export interface WorkerViewTransfer {
  /** Interleaved [x, y, radius] * nodeCount */
  coords: Float32Array;
  /** Interleaved [colorIndex, communityIndex] * nodeCount */
  nodeMeta: Uint32Array;
  /** Interleaved [x, y, radius] * communityCount */
  supernodeBounds: Float32Array;
  /** Interleaved [sourceIndex, targetIndex, evidenceCount] * linkCount */
  linkEndpoints: Uint32Array;
  /** Optional interleaved [sx, sy, sz] * nodeCount when sphere is enabled */
  sphereCoords: Float32Array | null;
  nodes: WorkerNodeMetaRow[];
  links: WorkerLinkMetaRow[];
  communities: WorkerCommunityMeta[];
  counts: GraphVizCounts | null;
  level: string | null;
  generationId: string | null;
  warnings: string[];
  expandedCommunities: string[];
  totalIndexedNodes: number;
  totalIndexedLinks: number;
  hierarchical: boolean;
}

export interface WorkerSearchMatch {
  id: string;
  name: string;
  label: string;
  path?: string;
  kind?: string;
  community: string;
  language?: string;
  lang?: string;
  degree?: number;
  collapsed: boolean;
}

export interface WorkerTraceConnection {
  side: "outgoing" | "incoming" | "related";
  node: WorkerSearchMatch;
  link: GraphVizLink;
}

export type WorkerResponse =
  | { id: number; ok: true; type: "ack" }
  | { id: number; ok: true; type: "view"; view: WorkerViewTransfer }
  | { id: number; ok: true; type: "expandForNode"; view: WorkerViewTransfer; found: boolean; community: string | null }
  | { id: number; ok: true; type: "search"; total: number; matches: WorkerSearchMatch[] }
  | {
      id: number;
      ok: true;
      type: "trace";
      ids: string[];
      truncated: boolean;
      visitedEdges: number;
      connections: WorkerTraceConnection[];
    }
  | { id: number; ok: false; error: string };

/**
 * Self-contained worker entry point. Must NOT reference any module-level runtime
 * bindings so `(${graphWorkerBootstrap.toString()})(self)` runs identically inside
 * an inline Blob Web Worker and in-process fallback.
 */
export function graphWorkerBootstrap(scope: WorkerScopeLike): void {
  const DOC_EXTENT = 1000;
  const SUPERNODE_PREFIX = "__supernode__:";
  const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));
  const CAP_FILL = 0.8;
  const MAX_RELAX_PASSES = 24;
  const RELAX_PAIR_BUDGET = 6_000_000;
  const MAX_SCAN_NODES = 500_000;
  const MAX_SCAN_LINKS = 2_000_000;
  const DEFAULT_COLLAPSE_THRESHOLD = 500;
  const MAX_VISIBLE_LINKS = 50_000;
  const MAX_REFINE_COMMUNITY = 2500;

  interface IndexedNode {
    id: string;
    name: string;
    label: string;
    kind?: string;
    path?: string;
    area?: string;
    community?: string;
    language?: string;
    lang?: string;
    line?: number;
    degree: number;
    val?: number;
    file_count?: number;
    summary?: string;
    entry?: boolean;
    boundary_hub?: boolean;
    boundary_count?: number;
    documentation?: boolean;
    flags?: GraphVizNodeFlag[];
    suppliedX?: number;
    suppliedY?: number;
    communityName: string;
    communityIdx: number;
    colorIndex: number;
    baseRadius: number;
    searchPath?: string;
    searchHaystack?: string;
    isTestPath?: boolean;
    isGeneratedPath?: boolean;
    langKey?: string;
  }

  interface IndexedLink {
    sourceIdx: number;
    targetIdx: number;
    kind?: string;
    confidence: number | null;
    resolution?: string;
    label?: string;
    evidence_count: number;
    undirected: boolean;
  }

  interface CommunityRecord {
    name: string;
    label: string;
    colorIndex: number;
    members: number[]; // indices into state.nodes, sorted by degree desc then id asc
    diskX: number;
    diskY: number;
    diskRadius: number;
    superX: number;
    superY: number;
    superRadius: number;
    totalCount: number;
    hasSuppliedCoords: boolean;
    capCenter: { x: number; y: number; z: number } | null;
    capTheta: number;
    // Cached local member flat coordinates (parallel to `members`)
    memberX: Float32Array | null;
    memberY: Float32Array | null;
    memberR: Float32Array | null;
    // Cached local member sphere coordinates (interleaved 3 * members.length)
    memberSphere: Float32Array | null;
    labelsAssigned: boolean;
  }

  interface WorkerState {
    width: number;
    height: number;
    level: string | null;
    generationId: string | null;
    warnings: string[];
    rawCounts: GraphVizCounts | null;
    rawNodeRowCount: number;
    rawLinkRowCount: number;
    nodes: IndexedNode[];
    nodeIndexById: Map<string, number>;
    links: IndexedLink[];
    outgoing: Map<number, number[]> | null;
    incoming: Map<number, number[]> | null;
    related: Map<number, number[]> | null;
    communities: CommunityRecord[];
    communityIndexByName: Map<string, number>;
    expanded: Set<string>;
    hierarchical: boolean;
    hasAnySuppliedCoords: boolean;
    fitScale: number;
    offsetX: number;
    offsetY: number;
    spherePrepared: boolean;
  }

  interface PendingStream {
    meta: WorkerLoadBeginMeta;
    options?: WorkerLoadOptions;
    nodes: unknown[];
    links: unknown[];
  }

  let state: WorkerState | null = null;
  let pendingStream: PendingStream | null = null;

  function ensureAdjacency(st: WorkerState): {
    outgoing: Map<number, number[]>;
    incoming: Map<number, number[]>;
    related: Map<number, number[]>;
  } {
    if (st.outgoing && st.incoming && st.related) {
      return { outgoing: st.outgoing, incoming: st.incoming, related: st.related };
    }
    const outgoing = new Map<number, number[]>();
    const incoming = new Map<number, number[]>();
    const related = new Map<number, number[]>();
    for (let i = 0; i < st.links.length; i++) {
      const lk = st.links[i];
      if (lk.undirected) {
        const r1 = related.get(lk.sourceIdx);
        if (r1) r1.push(i); else related.set(lk.sourceIdx, [i]);
        if (lk.targetIdx !== lk.sourceIdx) {
          const r2 = related.get(lk.targetIdx);
          if (r2) r2.push(i); else related.set(lk.targetIdx, [i]);
        }
      } else {
        const o = outgoing.get(lk.sourceIdx);
        if (o) o.push(i); else outgoing.set(lk.sourceIdx, [i]);
        const inc = incoming.get(lk.targetIdx);
        if (inc) inc.push(i); else incoming.set(lk.targetIdx, [i]);
      }
    }
    st.outgoing = outgoing;
    st.incoming = incoming;
    st.related = related;
    return { outgoing, incoming, related };
  }

  function asRecord(v: unknown): Record<string, unknown> | null {
    return typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  }

  function asFinite(n: unknown, fallback = 0): number {
    return typeof n === "number" && Number.isFinite(n) ? n : fallback;
  }

  function clampCount(value: unknown): number {
    return Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.floor(asFinite(value))));
  }

  function textValue(value: unknown): string | undefined {
    return typeof value === "string" && value.length <= 16_384 ? value : undefined;
  }

  function compare(a: string, b: string): number {
    return a < b ? -1 : a > b ? 1 : 0;
  }

  function nodeCommunityName(community?: string, area?: string): string {
    return (community || area || "").trim() || "_";
  }

  function isGraphTestPath(path: string): boolean {
    const parts = path.replace(/\\/g, "/").split("/");
    const stem = (parts.pop() || "").replace(/\.[^.]+$/, "");
    return (
      parts.some((part) => /^(?:__)?(?:tests?|specs?)(?:__)?$/i.test(part)) ||
      /(?:^test[_.-]|[._-](?:tests?|specs?)$|(?:Tests?|Specs?)$)/.test(stem)
    );
  }

  function isGeneratedPath(path: string): boolean {
    return (
      /(^|\/)(generated|__generated__|vendor|vendored|node_modules|dist|build|target)(\/|$)/i.test(path) ||
      /(?:\.generated|\.g|\.min)\.[^/]+$/i.test(path)
    );
  }

  function looksLikeFilePath(candidate: string): boolean {
    if (!candidate) return false;
    if (candidate.includes("/") || candidate.includes("\\")) return true;
    if (/\.[a-z0-9]{1,10}$/i.test(candidate)) return true;
    return /^(?:Dockerfile|Makefile|CMakeLists\.txt|Justfile|Vagrantfile|Gemfile|Rakefile|LICENSE|README)$/i.test(candidate);
  }

  function nodeFilePath(id: string): string | null {
    const idx = id.indexOf("::");
    if (idx > 0) {
      const prefix = id.slice(0, idx);
      return looksLikeFilePath(prefix) ? prefix : null;
    }
    return looksLikeFilePath(id) ? id : null;
  }

  function resolveLanguageKey(input: string): string {
    const raw = input.trim().toLowerCase().replace(/\\/g, "/");
    if (!raw) return "file";
    const direct: Record<string, string> = {
      ts: "typescript", tsx: "typescript", typescript: "typescript",
      js: "javascript", jsx: "javascript", mjs: "javascript", cjs: "javascript", javascript: "javascript",
      rs: "rust", rust: "rust",
      py: "python", python: "python",
      go: "go", golang: "go",
      swift: "swift",
      java: "java",
      kt: "kotlin", kts: "kotlin", kotlin: "kotlin",
      c: "c", h: "c",
      cpp: "cpp", cc: "cpp", cxx: "cpp", hpp: "cpp", "c++": "cpp",
      cs: "csharp", csharp: "csharp", "c#": "csharp",
      rb: "ruby", ruby: "ruby",
      php: "php",
      svelte: "svelte",
      vue: "vue",
      html: "html", htm: "html",
      css: "css", scss: "css", sass: "css", less: "css",
      json: "json",
      yaml: "yaml", yml: "yaml",
      toml: "toml",
      md: "markdown", mdx: "markdown", markdown: "markdown",
      sh: "shell", bash: "shell", zsh: "shell", shell: "shell",
      sql: "sql",
      dockerfile: "docker", docker: "docker",
    };
    if (direct[raw]) return direct[raw];
    const base = raw.split("/").pop() || "";
    if (direct[base]) return direct[base];
    const dot = base.lastIndexOf(".");
    if (dot >= 0) {
      const ext = base.slice(dot + 1);
      if (direct[ext]) return direct[ext];
    }
    return "file";
  }

  function nodeLangKey(node: { language?: string; lang?: string; path?: string; id: string; kind?: string; name: string }): string {
    const candidates = [node.language, node.lang, node.path, nodeFilePath(node.id), node.kind === "file" ? node.name : ""];
    for (let i = 0; i < candidates.length; i++) {
      const k = resolveLanguageKey(candidates[i] ?? "");
      if (k !== "file") return k;
    }
    return "file";
  }

  function splitSegments(path: string): string[] {
    return path.replace(/\\/g, "/").split("/").filter(Boolean);
  }

  function disambiguateSuffixes(
    ids: string[],
    segmentsFor: (id: string) => string[],
    fallbackFor: (id: string) => string,
  ): Map<string, string> {
    const result = new Map<string, string>();
    const segsById = new Map<string, string[]>();
    const depthById = new Map<string, number>();
    for (const id of ids) {
      segsById.set(id, segmentsFor(id));
      depthById.set(id, 1);
    }
    const labelAt = (id: string, depth: number): string => {
      const segs = segsById.get(id) ?? [];
      if (!segs.length) return fallbackFor(id);
      return segs.slice(-Math.min(depth, segs.length)).join("/");
    };
    let active = ids;
    for (let step = 0; step < 32 && active.length > 0; step++) {
      const buckets = new Map<string, string[]>();
      for (const id of active) {
        const lbl = labelAt(id, depthById.get(id) ?? 1);
        const list = buckets.get(lbl);
        if (list) list.push(id);
        else buckets.set(lbl, [id]);
      }
      const nextActive: string[] = [];
      for (const [lbl, group] of buckets) {
        if (group.length === 1) {
          result.set(group[0], lbl);
        } else {
          let anyGrew = false;
          for (const id of group) {
            const d = depthById.get(id) ?? 1;
            const maxLen = (segsById.get(id) ?? []).length;
            if (d < maxLen) {
              depthById.set(id, d + 1);
              anyGrew = true;
            }
          }
          if (anyGrew) {
            for (const id of group) nextActive.push(id);
          } else {
            for (const id of group) result.set(id, fallbackFor(id));
          }
        }
      }
      active = nextActive;
    }
    for (const id of active) result.set(id, fallbackFor(id));
    return result;
  }

  function normalizeCounts(raw: unknown): GraphVizCounts | null {
    const value = asRecord(raw);
    if (!value) return null;
    const nodes_shown = clampCount(value.nodes_shown);
    const nodes_total = Math.max(nodes_shown, clampCount(value.nodes_total));
    const nodes_collapsed = value.nodes_collapsed != null ? clampCount(value.nodes_collapsed) : undefined;
    const nodes_navigable = value.nodes_navigable != null ? clampCount(value.nodes_navigable) : undefined;
    const effectiveNavigable = nodes_navigable ?? nodes_shown;
    return {
      nodes_shown,
      nodes_total,
      nodes_truncated: value.nodes_truncated === true || effectiveNavigable < nodes_total,
      links_shown: value.links_shown != null ? clampCount(value.links_shown) : undefined,
      links_total: value.links_total != null ? Math.max(clampCount(value.links_shown), clampCount(value.links_total)) : undefined,
      max_nodes: value.max_nodes != null ? clampCount(value.max_nodes) : undefined,
      ...(nodes_collapsed != null ? { nodes_collapsed } : {}),
      ...(nodes_navigable != null ? { nodes_navigable } : {}),
    };
  }

  function graphCoverageValid(raw: unknown): boolean {
    const value = asRecord(raw);
    const indexed = value?.indexed_total;
    const inSubs = value?.in_subsystems;
    return (
      typeof indexed === "number" &&
      typeof inSubs === "number" &&
      Number.isSafeInteger(indexed) &&
      Number.isSafeInteger(inSubs) &&
      indexed >= 0 &&
      inSubs >= 0 &&
      inSubs <= indexed
    );
  }

  function communityCaption(name: string, nodes: IndexedNode[], memberIndices: number[]): { label: string; directory: string } {
    if (name !== "_" && !/^community[-_]\d+$/.test(name)) return { label: name, directory: "" };
    const uniquePaths = new Set<string>();
    for (let i = 0; i < memberIndices.length; i++) {
      const p = nodes[memberIndices[i]].path;
      if (p) uniquePaths.add(p.replace(/\\/g, "/"));
    }
    const sourcePaths: string[] = [];
    const allPaths: string[] = [];
    for (const p of uniquePaths) {
      allPaths.push(p);
      if (!isGraphTestPath(p)) sourcePaths.push(p);
    }
    const chosen = sourcePaths.length ? sourcePaths : allPaths;
    const directories = new Map<string, number>();
    const whole = new Map<string, string>();
    for (let i = 0; i < chosen.length; i++) {
      const parts = chosen[i].split("/");
      parts.pop();
      const directory = parts.slice(-2).join("/");
      if (directory) {
        directories.set(directory, (directories.get(directory) ?? 0) + 1);
        if (!whole.has(directory)) whole.set(directory, parts.join("/"));
      }
    }
    let topDir = "";
    let topCount = -1;
    for (const [dir, c] of directories) {
      if (c > topCount || (c === topCount && compare(dir, topDir) < 0)) {
        topDir = dir;
        topCount = c;
      }
    }
    if (topDir) return { label: topDir, directory: whole.get(topDir) ?? topDir };
    return { label: name === "_" ? "Ungrouped" : name.replace(/^community[-_]/, "Group "), directory: "" };
  }

  function normalizeSphere(x: number, y: number, z: number): { x: number; y: number; z: number } {
    const len = Math.hypot(x, y, z);
    if (len < 1e-12) return { x: 0, y: 0, z: 1 };
    return { x: x / len, y: y / len, z: z / len };
  }

  function snakeFibonacci(count: number): Array<{ x: number; y: number; z: number }> {
    const raw: Array<{ x: number; y: number; z: number; lon: number }> = [];
    for (let i = 0; i < count; i++) {
      const z = 1 - (2 * (i + 0.5)) / count;
      const r = Math.sqrt(Math.max(0, 1 - z * z));
      const lon = i * GOLDEN_ANGLE;
      raw.push({ x: r * Math.cos(lon), y: z, z: r * Math.sin(lon), lon: Math.atan2(r * Math.sin(lon), r * Math.cos(lon)) });
    }
    const bands = Math.max(1, Math.round(Math.sqrt(count)));
    const out: Array<{ x: number; y: number; z: number }> = [];
    for (let b = 0; b < bands; b++) {
      const lo = Math.floor((b * count) / bands);
      const hi = Math.floor(((b + 1) * count) / bands);
      const band = raw.slice(lo, hi).sort((p, q) => p.lon - q.lon);
      if (b % 2 === 1) band.reverse();
      for (let k = 0; k < band.length; k++) out.push({ x: band[k].x, y: band[k].y, z: band[k].z });
    }
    return out;
  }

  function perpendicular(c: { x: number; y: number; z: number }): { x: number; y: number; z: number } {
    const ax = Math.abs(c.x), ay = Math.abs(c.y), az = Math.abs(c.z);
    const axis = ax <= ay && ax <= az ? { x: 1, y: 0, z: 0 } : ay <= az ? { x: 0, y: 1, z: 0 } : { x: 0, y: 0, z: 1 };
    return normalizeSphere(
      axis.y * c.z - axis.z * c.y,
      axis.z * c.x - axis.x * c.z,
      axis.x * c.y - axis.y * c.x,
    );
  }

  function ensureSpherePrepared(st: WorkerState): void {
    if (st.spherePrepared || st.communities.length === 0) return;
    const total = Math.max(1, st.nodes.length);
    const orderedByName = [...st.communities].sort((a, b) => compare(a.name, b.name));
    const centers = snakeFibonacci(orderedByName.length);
    const caps = orderedByName.map((comm, i) => {
      const cosTheta = Math.max(-1, 1 - (2 * CAP_FILL * comm.members.length) / total);
      return { comm, theta: Math.acos(cosTheta), center: centers[i] };
    });
    const n = caps.length;
    if (n >= 2) {
      const pairs = (n * (n - 1)) / 2;
      const passes = Math.min(MAX_RELAX_PASSES, Math.floor(RELAX_PAIR_BUDGET / pairs));
      const dx = new Float64Array(n), dy = new Float64Array(n), dz = new Float64Array(n);
      for (let pass = 0; pass < passes; pass++) {
        dx.fill(0); dy.fill(0); dz.fill(0);
        let moved = false;
        for (let i = 0; i < n; i++) {
          const a = caps[i].center;
          for (let j = i + 1; j < n; j++) {
            const b = caps[j].center;
            const want = (caps[i].theta + caps[j].theta) * 0.85;
            if (want >= Math.PI) continue;
            const dot = Math.max(-1, Math.min(1, a.x * b.x + a.y * b.y + a.z * b.z));
            const gap = Math.acos(dot);
            if (gap >= want) continue;
            const tax = a.x * dot - b.x, tay = a.y * dot - b.y, taz = a.z * dot - b.z;
            const tbx = b.x * dot - a.x, tby = b.y * dot - a.y, tbz = b.z * dot - a.z;
            const la = Math.hypot(tax, tay, taz), lb = Math.hypot(tbx, tby, tbz);
            if (la < 1e-9 || lb < 1e-9) continue;
            const push = (want - gap) * 0.5;
            dx[i] += (tax / la) * push; dy[i] += (tay / la) * push; dz[i] += (taz / la) * push;
            dx[j] += (tbx / lb) * push; dy[j] += (tby / lb) * push; dz[j] += (tbz / lb) * push;
            moved = true;
          }
        }
        if (!moved) break;
        for (let i = 0; i < n; i++) {
          const c = caps[i].center;
          caps[i].center = normalizeSphere(c.x + dx[i], c.y + dy[i], c.z + dz[i]);
        }
      }
    }
    for (let i = 0; i < caps.length; i++) {
      caps[i].comm.capCenter = caps[i].center;
      caps[i].comm.capTheta = caps[i].theta;
    }
    st.spherePrepared = true;
  }

  function ensureCommunityFlatLayout(st: WorkerState, comm: CommunityRecord): void {
    if (comm.memberX && comm.memberY && comm.memberR) return;
    const len = comm.members.length;
    const mx = new Float32Array(len);
    const my = new Float32Array(len);
    const mr = new Float32Array(len);
    const fit = st.fitScale;
    const radiusScale = Math.min(1.6, fit);
    const scaleDoc = st.level === "doc";

    for (let k = 0; k < len; k++) {
      const node = st.nodes[comm.members[k]];
      if (node.suppliedX !== undefined && node.suppliedY !== undefined) {
        mx[k] = scaleDoc ? 24 + (node.suppliedX * (st.width - 48)) / DOC_EXTENT : node.suppliedX;
        my[k] = scaleDoc ? 24 + (node.suppliedY * (st.height - 48)) / DOC_EXTENT : node.suppliedY;
        mr[k] = node.baseRadius;
      } else {
        const angle = k * GOLDEN_ANGLE;
        const distance = 24 * Math.sqrt(k);
        mx[k] = st.offsetX + (comm.diskX + Math.cos(angle) * distance) * fit;
        my[k] = st.offsetY + (comm.diskY + Math.sin(angle) * distance) * fit;
        mr[k] = node.baseRadius * radiusScale;
      }
    }

    // Bounded intra-community dependency refinement (deterministic, preserves slots & spacing).
    if (!comm.hasSuppliedCoords && len > 2 && len <= MAX_REFINE_COMMUNITY && st.links.length > 0) {
      const { outgoing, incoming, related } = ensureAdjacency(st);
      const localSlot = new Map<number, number>();
      for (let k = 0; k < len; k++) localSlot.set(comm.members[k], k);
      const localNeighbors: number[][] = Array.from({ length: len }, () => []);
      for (let k = 0; k < len; k++) {
        const globalIdx = comm.members[k];
        const out = outgoing.get(globalIdx);
        if (out) {
          for (let j = 0; j < out.length; j++) {
            const other = localSlot.get(st.links[out[j]].targetIdx);
            if (other !== undefined && other !== k) localNeighbors[k].push(other);
          }
        }
        const inc = incoming.get(globalIdx);
        if (inc) {
          for (let j = 0; j < inc.length; j++) {
            const other = localSlot.get(st.links[inc[j]].sourceIdx);
            if (other !== undefined && other !== k) localNeighbors[k].push(other);
          }
        }
        const rel = related.get(globalIdx);
        if (rel) {
          for (let j = 0; j < rel.length; j++) {
            const lk = st.links[rel[j]];
            const otherGlobal = lk.sourceIdx === globalIdx ? lk.targetIdx : lk.sourceIdx;
            const other = localSlot.get(otherGlobal);
            if (other !== undefined && other !== k) localNeighbors[k].push(other);
          }
        }
        localNeighbors[k].sort((a, b) => a - b);
      }
      let visits = 0;
      const budget = 500_000;
      outer: for (let pass = 0; pass < 6; pass++) {
        for (let i = 0; i < len; i++) {
          const from = localNeighbors[i];
          for (let trial = 0; trial < 3; trial++) {
            const j = (i + 1 + ((i * 31 + pass * 131 + trial * 47) % len)) % len;
            if (i === j) continue;
            const to = localNeighbors[j];
            visits += from.length + to.length;
            if (visits > budget) break outer;
            let delta = 0;
            const ax = mx[i], ay = my[i], bx = mx[j], by = my[j];
            for (let t = 0; t < from.length; t++) {
              const n = from[t];
              if (n === j) continue;
              const nx = mx[n], ny = my[n];
              delta += (bx - nx) * (bx - nx) + (by - ny) * (by - ny) - (ax - nx) * (ax - nx) - (ay - ny) * (ay - ny);
            }
            for (let t = 0; t < to.length; t++) {
              const n = to[t];
              if (n === i) continue;
              const nx = mx[n], ny = my[n];
              delta += (ax - nx) * (ax - nx) + (ay - ny) * (ay - ny) - (bx - nx) * (bx - nx) - (by - ny) * (by - ny);
            }
            if (delta < -1e-8) {
              mx[i] = bx; my[i] = by;
              mx[j] = ax; my[j] = ay;
            }
          }
        }
      }
    }

    comm.memberX = mx;
    comm.memberY = my;
    comm.memberR = mr;
  }

  function ensureCommunitySphereLayout(st: WorkerState, comm: CommunityRecord): void {
    ensureSpherePrepared(st);
    if (comm.memberSphere || !comm.capCenter) return;
    const n = comm.members.length;
    const out = new Float32Array(n * 3);
    const c = comm.capCenter;
    const u = perpendicular(c);
    const v = { x: c.y * u.z - c.z * u.y, y: c.z * u.x - c.x * u.z, z: c.x * u.y - c.y * u.x };
    for (let k = 0; k < n; k++) {
      const phi = n === 1 ? 0 : comm.capTheta * Math.sqrt(k / (n - 1 + 0.5));
      const alpha = k * GOLDEN_ANGLE;
      const sp = Math.sin(phi), cp = Math.cos(phi);
      const ca = Math.cos(alpha), sa = Math.sin(alpha);
      const pt = normalizeSphere(
        c.x * cp + sp * (u.x * ca + v.x * sa),
        c.y * cp + sp * (u.y * ca + v.y * sa),
        c.z * cp + sp * (u.z * ca + v.z * sa),
      );
      out[k * 3] = pt.x;
      out[k * 3 + 1] = pt.y;
      out[k * 3 + 2] = pt.z;
    }
    comm.memberSphere = out;
  }

  function ensureCommunityLabels(st: WorkerState, comm: CommunityRecord): void {
    if (comm.labelsAssigned) return;
    comm.labelsAssigned = true;
    const byKind = new Map<string, number[]>();
    for (let k = 0; k < comm.members.length; k++) {
      const idx = comm.members[k];
      const kind = st.nodes[idx].kind ?? "";
      const list = byKind.get(kind);
      if (list) list.push(idx);
      else byKind.set(kind, [idx]);
    }
    for (const group of byKind.values()) {
      if (group.length <= 1) {
        const node = st.nodes[group[0]];
        node.label = node.name || node.id;
        continue;
      }
      const idList = group.map((idx) => st.nodes[idx].id);
      const byId = new Map<string, IndexedNode>();
      const segs = new Map<string, string[]>();
      for (let i = 0; i < group.length; i++) {
        const node = st.nodes[group[i]];
        byId.set(node.id, node);
        const path = node.path?.trim() || node.area?.trim() || nodeFilePath(node.id) || node.id;
        const parts = splitSegments(path);
        const name = node.name || node.id;
        if (parts.length === 0 || parts[parts.length - 1] !== name) parts.push(name);
        segs.set(node.id, parts);
      }
      const labels = disambiguateSuffixes(
        idList,
        (id) => segs.get(id) ?? [],
        (id) => byId.get(id)?.name || id,
      );
      for (let i = 0; i < group.length; i++) {
        const node = st.nodes[group[i]];
        node.label = labels.get(node.id) ?? (node.name || node.id);
      }
    }
  }

  function loadPayload(payload: unknown, options?: WorkerLoadOptions): WorkerViewTransfer {
    const width = Math.max(160, asFinite(options?.width, 800));
    const height = Math.max(160, asFinite(options?.height, 560));
    const collapseThreshold =
      typeof options?.collapseThreshold === "number" && Number.isFinite(options.collapseThreshold)
        ? Math.max(0, Math.floor(options.collapseThreshold))
        : DEFAULT_COLLAPSE_THRESHOLD;
    const includeSphere = options?.includeSphere === true;

    const data = asRecord(payload) ?? {};
    const nodeRows: unknown[] = Array.isArray(data.nodes) ? data.nodes : [];
    const linkRows: unknown[] = Array.isArray(data.links) ? data.links : [];
    const rawCounts = normalizeCounts(data.counts);
    const warnings: string[] = [];
    const coverage = asRecord(data.meta)?.coverage;
    if (coverage != null && !graphCoverageValid(coverage)) {
      warnings.push("Invalid subsystem coverage metadata; indexed-file coverage is unavailable.");
    }
    if (payload != null && (!Array.isArray(data.nodes) || !Array.isArray(data.links))) {
      warnings.push("Invalid graph payload: nodes and links must be arrays.");
    }

    const nodeIds = new Map<string, GraphVizNode | null>();
    let invalidNodes = 0;
    const scanNodes = Math.min(nodeRows.length, MAX_SCAN_NODES);
    for (let i = 0; i < scanNodes; i++) {
      const row = asRecord(nodeRows[i]);
      const id = textValue(row?.id);
      if (!row || !id) {
        invalidNodes++;
        continue;
      }
      if (nodeIds.has(id)) {
        invalidNodes += nodeIds.get(id) === null ? 1 : 2;
        nodeIds.set(id, null);
        continue;
      }
      const flags =
        Array.isArray(row.flags) && row.flags.length > 0
          ? row.flags.slice(0, 50).flatMap((raw: unknown) => {
              const flag = asRecord(raw);
              const name = textValue(flag?.flag);
              return name ? [{ flag: name, confidence: textValue(flag?.confidence) }] : [];
            })
          : undefined;
      nodeIds.set(id, {
        id,
        name: textValue(row.name) || id,
        path: textValue(row.path),
        kind: textValue(row.kind),
        community: textValue(row.community),
        area: textValue(row.area),
        language: textValue(row.language),
        lang: textValue(row.lang),
        degree: Math.max(0, asFinite(row.degree, asFinite(row.val, 1))),
        val: asFinite(row.val),
        file_count: clampCount(row.file_count),
        summary: textValue(row.summary),
        line: clampCount(row.line),
        entry: row.entry === true,
        boundary_hub: row.boundary_hub === true,
        boundary_count: clampCount(row.boundary_count),
        flags,
        documentation: row.documentation === true,
        x: typeof row.x === "number" && Number.isFinite(row.x) && Math.abs(row.x) <= 1e7 ? row.x : undefined,
        y: typeof row.y === "number" && Number.isFinite(row.y) && Math.abs(row.y) <= 1e7 ? row.y : undefined,
      });
    }

    if (invalidNodes) warnings.push(`${invalidNodes} invalid or ambiguous node rows omitted.`);
    if (scanNodes < nodeRows.length) {
      warnings.push(`Examined ${scanNodes} of ${nodeRows.length} node rows; input exceeds the processing limit.`);
    }
    const projection = asRecord(asRecord(data.meta)?.projection);
    const omitted = clampCount(projection?.invalid_nodes) + clampCount(projection?.invalid_edges);
    if (omitted) warnings.push(`${omitted} invalid or unresolved graph records omitted by the index projection.`);

    // Deterministic node order by code point of `id` ensures complete order-invariance.
    const validNodes: GraphVizNode[] = [];
    for (const v of nodeIds.values()) {
      if (v !== null) validNodes.push(v);
    }
    validNodes.sort((a, b) => compare(a.id, b.id));

    // Deterministic community color indices (alphabetical by community name).
    const commNameSet = new Set<string>();
    let hasAnySuppliedCoords = false;
    for (let i = 0; i < validNodes.length; i++) {
      const n = validNodes[i];
      commNameSet.add(nodeCommunityName(n.community, n.area));
      if (n.x !== undefined && n.y !== undefined) hasAnySuppliedCoords = true;
    }
    const sortedCommNames = [...commNameSet].sort(compare);
    const colorByComm = new Map<string, number>();
    for (let i = 0; i < sortedCommNames.length; i++) colorByComm.set(sortedCommNames[i], i);

    const nodes: IndexedNode[] = new Array(validNodes.length);
    const nodeIndexById = new Map<string, number>();
    const membersByComm = new Map<string, number[]>();

    for (let i = 0; i < validNodes.length; i++) {
      const raw = validNodes[i];
      const commName = nodeCommunityName(raw.community, raw.area);
      const degree = Math.max(1, asFinite(raw.degree, asFinite(raw.val, 1)));
      const entry: IndexedNode = {
        id: raw.id,
        name: raw.name || raw.id,
        label: raw.name || raw.id,
        kind: raw.kind,
        path: raw.path,
        area: raw.area,
        community: raw.community,
        language: raw.language,
        lang: raw.lang,
        line: raw.line,
        degree: raw.degree ?? 0,
        val: raw.val,
        file_count: raw.file_count,
        summary: raw.summary,
        entry: raw.entry,
        boundary_hub: raw.boundary_hub,
        boundary_count: raw.boundary_count,
        documentation: raw.documentation,
        flags: raw.flags,
        suppliedX: raw.x,
        suppliedY: raw.y,
        communityName: commName,
        communityIdx: 0,
        colorIndex: colorByComm.get(commName) ?? 0,
        baseRadius: Math.min(9, 4 + Math.sqrt(degree)),
      };
      nodes[i] = entry;
      nodeIndexById.set(raw.id, i);
      const list = membersByComm.get(commName);
      if (list) list.push(i);
      else membersByComm.set(commName, [i]);
    }

    // Numeric-key link deduplication (replaces JSON.stringify).
    const stride = Math.max(1, nodes.length);
    const useBigInt = stride * stride * 1024 > Number.MAX_SAFE_INTEGER;
    const linkKeysNum = useBigInt ? null : new Set<number>();
    const linkKeysBig = useBigInt ? new Set<bigint>() : null;
    const strideBig = useBigInt ? BigInt(stride) : 0n;
    const kindIds = new Map<string, number>();
    let nextKindId = 0;
    const links: IndexedLink[] = [];
    let invalidLinks = 0;
    let duplicateLinks = 0;
    const scanLinks = Math.min(linkRows.length, MAX_SCAN_LINKS);

    for (let i = 0; i < scanLinks; i++) {
      const row = asRecord(linkRows[i]);
      const source = textValue(row?.source);
      const target = textValue(row?.target);
      if (!row || !source || !target) {
        invalidLinks++;
        continue;
      }
      const sourceIdx = nodeIndexById.get(source);
      const targetIdx = nodeIndexById.get(target);
      if (sourceIdx === undefined || targetIdx === undefined) {
        invalidLinks++;
        continue;
      }
      const kind = textValue(row.kind);
      const kindKey = kind ?? "";
      let kindId = kindIds.get(kindKey);
      if (kindId === undefined) {
        kindId = nextKindId++;
        kindIds.set(kindKey, kindId);
      }
      if (linkKeysNum) {
        const key = (kindId * stride + sourceIdx) * stride + targetIdx;
        if (linkKeysNum.has(key)) {
          duplicateLinks++;
          continue;
        }
        linkKeysNum.add(key);
      } else {
        const key = (BigInt(kindId) * strideBig + BigInt(sourceIdx)) * strideBig + BigInt(targetIdx);
        if (linkKeysBig!.has(key)) {
          duplicateLinks++;
          continue;
        }
        linkKeysBig!.add(key);
      }
      const confidence =
        typeof row.confidence === "number" && Number.isFinite(row.confidence) && row.confidence >= 0 && row.confidence <= 1
          ? row.confidence
          : null;
      links.push({
        sourceIdx,
        targetIdx,
        kind,
        confidence,
        resolution: textValue(row.resolution),
        label: textValue(row.label),
        evidence_count: Math.max(1, clampCount(row.evidence_count)),
        undirected: kind === "neighbor",
      });
    }

    if (invalidLinks) warnings.push(`${invalidLinks} invalid links or links with ambiguous endpoints omitted.`);
    if (duplicateLinks) warnings.push(`${duplicateLinks} duplicate links merged.`);
    if (scanLinks < linkRows.length) {
      warnings.push(`Examined ${scanLinks} of ${linkRows.length} link rows; input exceeds the processing limit.`);
    }

    // Build deterministic community records and shelf-pack their disks.
    const communityCountsRaw = asRecord(data.communities);
    const directories = new Map<string, string>();
    const hubs = new Map<string, string>();
    const communities: CommunityRecord[] = [];

    for (const [name, members] of membersByComm) {
      // Hubs at center, ids break ties.
      members.sort((a, b) => nodes[b].baseRadius - nodes[a].baseRadius || compare(nodes[a].id, nodes[b].id));
      const hasSuppliedCoords = members.some((idx) => nodes[idx].suppliedX !== undefined && nodes[idx].suppliedY !== undefined);
      const cap = communityCaption(name, nodes, members);
      directories.set(name, cap.directory);
      const hubNode = nodes[members[0]];
      hubs.set(name, hubNode ? hubNode.name || hubNode.id : name);
      const diskRadius = 24 * Math.sqrt(members.length) + 34;
      communities.push({
        name,
        label: cap.label,
        colorIndex: colorByComm.get(name) ?? 0,
        members,
        diskX: 0,
        diskY: 0,
        diskRadius,
        superX: width / 2,
        superY: height / 2,
        superRadius: Math.min(26, Math.max(10, 8 + Math.sqrt(members.length) * 0.45)),
        totalCount: Math.max(members.length, clampCount(communityCountsRaw?.[name])),
        hasSuppliedCoords,
        capCenter: null,
        capTheta: 0,
        memberX: null,
        memberY: null,
        memberR: null,
        memberSphere: null,
        labelsAssigned: false,
      });
    }

    // Sort communities deterministically by size desc, then name asc.
    communities.sort((a, b) => b.members.length - a.members.length || compare(a.name, b.name));

    // Disambiguate colliding community labels.
    const labelCounts = new Map<string, number>();
    for (const c of communities) labelCounts.set(c.label, (labelCounts.get(c.label) ?? 0) + 1);
    const colliding = communities.filter((c) => (labelCounts.get(c.label) ?? 0) > 1 && c.label !== c.name);
    if (colliding.length > 0) {
      const byName = new Map(colliding.map((c) => [c.name, c]));
      const widened = disambiguateSuffixes(
        colliding.map((c) => c.name),
        (name) => splitSegments(directories.get(name) ?? ""),
        (name) => byName.get(name)?.label ?? name,
      );
      for (const c of colliding) {
        const w = widened.get(c.name);
        if (w && directories.get(c.name)) c.label = w;
        else if (hubs.get(c.name)) c.label += ` · ${hubs.get(c.name)}`;
      }
    }

    // Shelf-pack community disks.
    const area = communities.reduce((sum, g) => sum + (g.diskRadius * 2) ** 2, 0);
    const shelfWidth = Math.max((communities[0]?.diskRadius ?? 0) * 2, Math.sqrt((area * width) / height));
    let sx = 0, sy = 0, rowHeight = 0, usedWidth = 0;
    for (let i = 0; i < communities.length; i++) {
      const g = communities[i];
      const size = g.diskRadius * 2;
      if (sx > 0 && sx + size > shelfWidth) {
        sy += rowHeight;
        sx = 0;
        rowHeight = 0;
      }
      g.diskX = sx + g.diskRadius;
      g.diskY = sy + g.diskRadius;
      sx += size;
      rowHeight = Math.max(rowHeight, size);
      usedWidth = Math.max(usedWidth, sx);
    }
    const usedHeight = sy + rowHeight;
    const fitScale = Math.min((width - 48) / Math.max(1, usedWidth), (height - 64) / Math.max(1, usedHeight));
    const offsetX = (width - usedWidth * fitScale) / 2;
    const offsetY = (height - usedHeight * fitScale) / 2;

    const communityIndexByName = new Map<string, number>();
    for (let i = 0; i < communities.length; i++) {
      const c = communities[i];
      communityIndexByName.set(c.name, i);
      c.superX = offsetX + c.diskX * fitScale;
      c.superY = offsetY + c.diskY * fitScale;
      c.superRadius = Math.max(9, Math.min(26, Math.max(c.diskRadius * fitScale * 0.45, 8 + Math.sqrt(c.members.length) * 0.35)));
      for (let k = 0; k < c.members.length; k++) {
        nodes[c.members[k]].communityIdx = i;
      }
    }

    const hierarchical = !hasAnySuppliedCoords && nodes.length > collapseThreshold;
    const expanded = new Set<string>();
    if (!hierarchical) {
      for (let i = 0; i < communities.length; i++) expanded.add(communities[i].name);
    }

    const level = textValue(data.level) ?? null;
    const gen =
      typeof data.generation_id === "number" && Number.isFinite(data.generation_id)
        ? data.generation_id
        : textValue(data.generation_id);

    state = {
      width,
      height,
      level,
      generationId: gen == null ? null : String(gen),
      warnings,
      rawCounts,
      rawNodeRowCount: nodeRows.length,
      rawLinkRowCount: linkRows.length,
      nodes,
      nodeIndexById,
      links,
      outgoing: null,
      incoming: null,
      related: null,
      communities,
      communityIndexByName,
      expanded,
      hierarchical,
      hasAnySuppliedCoords,
      fitScale,
      offsetX,
      offsetY,
      spherePrepared: false,
    };

    return buildViewTransfer(state, includeSphere);
  }

  function buildViewTransfer(st: WorkerState, includeSphere: boolean): WorkerViewTransfer {
    if (includeSphere) ensureSpherePrepared(st);

    // Count visible nodes (supernodes for collapsed communities + members for expanded communities).
    let visibleNodeCount = 0;
    let collapsedSymbolCount = 0;
    for (let i = 0; i < st.communities.length; i++) {
      const c = st.communities[i];
      if (st.expanded.has(c.name)) {
        visibleNodeCount += c.members.length;
      } else {
        visibleNodeCount += 1;
        collapsedSymbolCount += c.members.length;
      }
    }

    const coords = new Float32Array(visibleNodeCount * 3);
    const nodeMeta = new Uint32Array(visibleNodeCount * 2);
    const sphereCoords = includeSphere ? new Float32Array(visibleNodeCount * 3) : null;
    const supernodeBounds = new Float32Array(st.communities.length * 3);
    const visibleNodes: WorkerNodeMetaRow[] = new Array(visibleNodeCount);
    const communitiesOut: WorkerCommunityMeta[] = new Array(st.communities.length);

    // Map each global node index -> visible node index (or supernode visible index if collapsed).
    const globalToVisible = new Int32Array(st.nodes.length);
    globalToVisible.fill(-1);

    let cursor = 0;
    for (let ci = 0; ci < st.communities.length; ci++) {
      const c = st.communities[ci];
      const isExpanded = st.expanded.has(c.name);
      if (isExpanded) {
        ensureCommunityFlatLayout(st, c);
        ensureCommunityLabels(st, c);
        if (includeSphere) ensureCommunitySphereLayout(st, c);
        const mx = c.memberX!;
        const my = c.memberY!;
        const mr = c.memberR!;
        const ms = c.memberSphere;
        let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
        for (let k = 0; k < c.members.length; k++) {
          const gIdx = c.members[k];
          const node = st.nodes[gIdx];
          const x = mx[k], y = my[k], r = mr[k];
          coords[cursor * 3] = x;
          coords[cursor * 3 + 1] = y;
          coords[cursor * 3 + 2] = r;
          nodeMeta[cursor * 2] = node.colorIndex;
          nodeMeta[cursor * 2 + 1] = ci;
          if (sphereCoords && ms) {
            sphereCoords[cursor * 3] = ms[k * 3];
            sphereCoords[cursor * 3 + 1] = ms[k * 3 + 1];
            sphereCoords[cursor * 3 + 2] = ms[k * 3 + 2];
          }
          visibleNodes[cursor] = {
            id: node.id,
            name: node.name,
            label: node.label,
            kind: node.kind,
            path: node.path,
            area: node.area,
            community: node.community,
            language: node.language,
            lang: node.lang,
            line: node.line,
            degree: node.degree,
            val: node.val,
            file_count: node.file_count,
            summary: node.summary,
            entry: node.entry,
            boundary_hub: node.boundary_hub,
            boundary_count: node.boundary_count,
            documentation: node.documentation,
            flags: node.flags,
          };
          globalToVisible[gIdx] = cursor;
          if (x - r < minX) minX = x - r;
          if (x + r > maxX) maxX = x + r;
          if (y - r < minY) minY = y - r;
          if (y + r > maxY) maxY = y + r;
          cursor++;
        }
        const bx = (minX + maxX) / 2;
        const by = (minY + maxY) / 2;
        let br = 0;
        for (let k = 0; k < c.members.length; k++) {
          const d = Math.hypot(mx[k] - bx, my[k] - by) + mr[k];
          if (d > br) br = d;
        }
        supernodeBounds[ci * 3] = Number.isFinite(bx) ? bx : c.superX;
        supernodeBounds[ci * 3 + 1] = Number.isFinite(by) ? by : c.superY;
        supernodeBounds[ci * 3 + 2] = Number.isFinite(br) ? br : c.superRadius;
      } else {
        // Collapsed community -> single supernode
        coords[cursor * 3] = c.superX;
        coords[cursor * 3 + 1] = c.superY;
        coords[cursor * 3 + 2] = c.superRadius;
        nodeMeta[cursor * 2] = c.colorIndex;
        nodeMeta[cursor * 2 + 1] = ci;
        if (sphereCoords && c.capCenter) {
          sphereCoords[cursor * 3] = c.capCenter.x;
          sphereCoords[cursor * 3 + 1] = c.capCenter.y;
          sphereCoords[cursor * 3 + 2] = c.capCenter.z;
        }
        const hub = st.nodes[c.members[0]];
        visibleNodes[cursor] = {
          id: `${SUPERNODE_PREFIX}${c.name}`,
          name: c.label,
          label: `${c.label} · ${c.members.length}`,
          kind: "supernode",
          community: c.name,
          language: hub?.language,
          lang: hub?.lang,
          path: hub?.path,
          degree: c.members.length,
          supernode: true,
          memberCount: c.members.length,
          expanded: false,
        };
        for (let k = 0; k < c.members.length; k++) {
          globalToVisible[c.members[k]] = cursor;
        }
        supernodeBounds[ci * 3] = c.superX;
        supernodeBounds[ci * 3 + 1] = c.superY;
        supernodeBounds[ci * 3 + 2] = c.superRadius;
        cursor++;
      }

      communitiesOut[ci] = {
        name: c.name,
        label: c.label,
        count: c.totalCount,
        shown: isExpanded ? c.members.length : c.members.length,
        colorIndex: c.colorIndex,
        expanded: isExpanded,
        hasBounds: !c.hasSuppliedCoords,
      };
    }

    // Aggregate links between visible nodes (numeric key deduplication).
    const vStride = Math.max(1, visibleNodeCount);
    const aggMap = new Map<number, { s: number; t: number; evidence: number; kind?: string; confidence: number | null; resolution?: string; label?: string }>();
    for (let i = 0; i < st.links.length; i++) {
      const lk = st.links[i];
      const vs = globalToVisible[lk.sourceIdx];
      const vt = globalToVisible[lk.targetIdx];
      if (vs < 0 || vt < 0 || vs === vt) continue;
      const key = vs * vStride + vt;
      const existing = aggMap.get(key);
      if (existing) {
        existing.evidence += lk.evidence_count;
      } else if (aggMap.size < MAX_VISIBLE_LINKS) {
        aggMap.set(key, {
          s: vs,
          t: vt,
          evidence: lk.evidence_count,
          kind: lk.kind,
          confidence: lk.confidence,
          resolution: lk.resolution,
          label: lk.label,
        });
      }
    }

    const aggLinks = [...aggMap.values()].sort((a, b) => a.s - b.s || a.t - b.t);
    const linkEndpoints = new Uint32Array(aggLinks.length * 3);
    const linkMeta: WorkerLinkMetaRow[] = new Array(aggLinks.length);
    for (let i = 0; i < aggLinks.length; i++) {
      const row = aggLinks[i];
      linkEndpoints[i * 3] = row.s;
      linkEndpoints[i * 3 + 1] = row.t;
      linkEndpoints[i * 3 + 2] = row.evidence;
      linkMeta[i] = {
        kind: row.kind,
        confidence: row.confidence,
        resolution: row.resolution,
        label: row.label,
      };
    }

    const nodesTotal = Math.max(st.rawNodeRowCount, st.rawCounts?.nodes_total ?? 0);
    const linksTotal = Math.max(st.rawLinkRowCount, st.rawCounts?.links_total ?? 0);
    const nodesNavigable = st.nodes.length;
    const serverTruncated = Boolean(st.rawCounts?.nodes_truncated) || nodesNavigable < nodesTotal;

    const effectiveCounts: GraphVizCounts = {
      nodes_shown: visibleNodeCount,
      nodes_total: nodesTotal,
      nodes_truncated: serverTruncated,
      links_shown: aggLinks.length,
      links_total: linksTotal,
      max_nodes: st.rawCounts?.max_nodes,
      nodes_collapsed: collapsedSymbolCount,
      nodes_navigable: nodesNavigable,
    };

    return {
      coords,
      nodeMeta,
      supernodeBounds,
      linkEndpoints,
      sphereCoords,
      nodes: visibleNodes,
      links: linkMeta,
      communities: communitiesOut,
      counts: effectiveCounts,
      level: st.level,
      generationId: st.generationId,
      warnings: st.warnings,
      expandedCommunities: [...st.expanded].sort(compare),
      totalIndexedNodes: st.nodes.length,
      totalIndexedLinks: st.links.length,
      hierarchical: st.hierarchical,
    };
  }

  function transferListFor(view: WorkerViewTransfer): Transferable[] {
    const list: Transferable[] = [
      view.coords.buffer,
      view.nodeMeta.buffer,
      view.supernodeBounds.buffer,
      view.linkEndpoints.buffer,
    ];
    if (view.sphereCoords) list.push(view.sphereCoords.buffer);
    return list;
  }

  function searchNodes(st: WorkerState, filters: WorkerSearchFilters): { total: number; matches: WorkerSearchMatch[] } {
    const q = (filters.query ?? "").trim().toLowerCase();
    const community = filters.community ?? null;
    const language = filters.language ?? null;
    const hideTests = filters.hideTests === true;
    const hideGenerated = filters.hideGenerated === true;
    const hideNotes = filters.hideNotes === true;
    const connectedOnly = filters.connectedOnly === true;
    const requiredFlags = filters.requiredFlags ?? [];
    const limit = Math.max(1, Math.min(500, filters.limit ?? 120));
    const offset = Math.max(0, filters.offset ?? 0);

    const matches: WorkerSearchMatch[] = [];
    let total = 0;
    const adj = connectedOnly ? ensureAdjacency(st) : null;

    for (let i = 0; i < st.nodes.length; i++) {
      const node = st.nodes[i];
      if (community && node.communityName !== community) continue;
      if (language) {
        if (node.langKey === undefined) node.langKey = nodeLangKey(node);
        if (node.langKey !== language) continue;
      }
      if (hideTests) {
        if (node.searchPath === undefined) node.searchPath = (node.path || nodeFilePath(node.id) || "").replace(/\\/g, "/");
        if (node.isTestPath === undefined) node.isTestPath = isGraphTestPath(node.searchPath);
        if (node.isTestPath) continue;
      }
      if (hideNotes && node.documentation === true) continue;
      if (hideGenerated) {
        if (node.searchPath === undefined) node.searchPath = (node.path || nodeFilePath(node.id) || "").replace(/\\/g, "/");
        if (node.isGeneratedPath === undefined) node.isGeneratedPath = isGeneratedPath(node.searchPath);
        if (node.isGeneratedPath) continue;
      }
      if (adj && !adj.incoming.has(i) && !adj.outgoing.has(i) && !adj.related.has(i)) continue;
      if (requiredFlags.length > 0) {
        const flags = node.flags ?? [];
        let ok = true;
        for (let f = 0; f < requiredFlags.length; f++) {
          if (!flags.some((item) => item.flag === requiredFlags[f])) {
            ok = false;
            break;
          }
        }
        if (!ok) continue;
      }
      if (q) {
        if (node.searchHaystack === undefined) {
          if (node.searchPath === undefined) node.searchPath = (node.path || nodeFilePath(node.id) || "").replace(/\\/g, "/");
          node.searchHaystack = `${node.name} ${node.searchPath} ${node.id}`.toLowerCase();
        }
        if (!node.searchHaystack.includes(q)) continue;
      }
      if (total >= offset && matches.length < limit) {
        matches.push({
          id: node.id,
          name: node.name,
          label: node.label,
          path: node.path,
          kind: node.kind,
          community: node.communityName,
          language: node.language,
          lang: node.lang,
          degree: node.degree,
          collapsed: !st.expanded.has(node.communityName),
        });
      }
      total++;
    }
    return { total, matches };
  }

  function traceNode(
    st: WorkerState,
    nodeId: string,
    direction: WorkerTraceDirection,
    depth: number,
  ): { ids: string[]; truncated: boolean; visitedEdges: number; connections: WorkerTraceConnection[] } {
    const rootIdx = st.nodeIndexById.get(nodeId);
    if (rootIdx === undefined) {
      return { ids: [], truncated: false, visitedEdges: 0, connections: [] };
    }
    const { outgoing, incoming, related } = ensureAdjacency(st);
    const hops = Number.isFinite(depth) ? Math.max(1, Math.min(3, Math.floor(depth))) : 1;
    const visited = new Set<number>([rootIdx]);
    const queue: Array<{ idx: number; depth: number }> = [{ idx: rootIdx, depth: 0 }];
    let visitedEdges = 0;
    let truncated = false;

    for (let cursor = 0; cursor < queue.length; cursor++) {
      const current = queue[cursor];
      if (current.depth >= hops) continue;
      const steps: Array<[Map<number, number[]>, "source" | "target" | "other"]> = [[related, "other"]];
      if (direction !== "incoming") steps.push([outgoing, "target"]);
      if (direction !== "outgoing") steps.push([incoming, "source"]);
      for (let s = 0; s < steps.length; s++) {
        const [adj, end] = steps[s];
        const edges = adj.get(current.idx);
        if (!edges) continue;
        for (let e = 0; e < edges.length; e++) {
          if (visitedEdges >= 50_000) {
            truncated = true;
            break;
          }
          visitedEdges++;
          const lk = st.links[edges[e]];
          const nextIdx = end === "other" ? (lk.sourceIdx === current.idx ? lk.targetIdx : lk.sourceIdx) : end === "target" ? lk.targetIdx : lk.sourceIdx;
          if (visited.has(nextIdx)) continue;
          if (visited.size >= 1000) {
            truncated = true;
            break;
          }
          visited.add(nextIdx);
          queue.push({ idx: nextIdx, depth: current.depth + 1 });
        }
        if (truncated) break;
      }
      if (truncated) break;
    }

    const toMatch = (idx: number): WorkerSearchMatch => {
      const n = st.nodes[idx];
      return {
        id: n.id,
        name: n.name,
        label: n.label,
        path: n.path,
        kind: n.kind,
        community: n.communityName,
        language: n.language,
        lang: n.lang,
        degree: n.degree,
        collapsed: !st.expanded.has(n.communityName),
      };
    };

    const connections: WorkerTraceConnection[] = [];
    const addSide = (side: "outgoing" | "incoming" | "related", edgeList: number[] | undefined): void => {
      if (!edgeList) return;
      for (let i = 0; i < edgeList.length && connections.length < 400; i++) {
        const lk = st.links[edgeList[i]];
        const otherIdx = side === "related" ? (lk.sourceIdx === rootIdx ? lk.targetIdx : lk.sourceIdx) : side === "outgoing" ? lk.targetIdx : lk.sourceIdx;
        const src = st.nodes[lk.sourceIdx];
        const dst = st.nodes[lk.targetIdx];
        connections.push({
          side,
          node: toMatch(otherIdx),
          link: {
            source: src.id,
            target: dst.id,
            kind: lk.kind,
            confidence: lk.confidence,
            resolution: lk.resolution,
            label: lk.label,
            evidence_count: lk.evidence_count,
          },
        });
      }
    };
    addSide("outgoing", outgoing.get(rootIdx));
    addSide("incoming", incoming.get(rootIdx));
    addSide("related", related.get(rootIdx));

    return {
      ids: [...visited].map((idx) => st.nodes[idx].id),
      truncated,
      visitedEdges,
      connections,
    };
  }

  scope.onmessage = (event: { data: WorkerRequest }) => {
    const req = event.data;
    try {
      if (req.type === "load") {
        const view = loadPayload(req.payload, req.options);
        scope.postMessage({ id: req.id, ok: true, type: "view", view }, transferListFor(view));
        return;
      }
      if (req.type === "loadRawJson") {
        const text =
          typeof req.json === "string"
            ? req.json
            : new TextDecoder().decode(new Uint8Array(req.json));
        const parsed: unknown = JSON.parse(text);
        const view = loadPayload(parsed, req.options);
        scope.postMessage({ id: req.id, ok: true, type: "view", view }, transferListFor(view));
        return;
      }
      if (req.type === "loadBegin") {
        pendingStream = {
          meta: req.meta,
          options: req.options,
          nodes: [],
          links: [],
        };
        scope.postMessage({ id: req.id, ok: true, type: "ack" });
        return;
      }
      if (req.type === "loadNodesChunk") {
        if (pendingStream) {
          for (let i = 0; i < req.nodes.length; i++) pendingStream.nodes.push(req.nodes[i]);
        }
        scope.postMessage({ id: req.id, ok: true, type: "ack" });
        return;
      }
      if (req.type === "loadLinksChunk") {
        if (pendingStream) {
          for (let i = 0; i < req.links.length; i++) pendingStream.links.push(req.links[i]);
        }
        scope.postMessage({ id: req.id, ok: true, type: "ack" });
        return;
      }
      if (req.type === "loadCommit") {
        const stream = pendingStream;
        pendingStream = null;
        if (!stream) {
          scope.postMessage({ id: req.id, ok: false, error: "No pending stream to commit" });
          return;
        }
        const reconstructed: unknown = stream.meta.isNullPayload
          ? null
          : {
              level: stream.meta.level,
              counts: stream.meta.counts,
              communities: stream.meta.communities,
              generation_id: stream.meta.generation_id,
              meta: stream.meta.meta,
              nodes: stream.meta.validShape ? stream.nodes : undefined,
              links: stream.meta.validShape ? stream.links : undefined,
            };
        const view = loadPayload(reconstructed, stream.options);
        scope.postMessage({ id: req.id, ok: true, type: "view", view }, transferListFor(view));
        return;
      }
      if (!state) {
        scope.postMessage({ id: req.id, ok: false, error: "Graph worker not initialized" });
        return;
      }
      if (req.type === "toggleCommunity") {
        if (state.communityIndexByName.has(req.community)) {
          if (state.expanded.has(req.community)) state.expanded.delete(req.community);
          else state.expanded.add(req.community);
        }
        const view = buildViewTransfer(state, req.includeSphere === true);
        scope.postMessage({ id: req.id, ok: true, type: "view", view }, transferListFor(view));
        return;
      }
      if (req.type === "setCommunityExpanded") {
        if (state.communityIndexByName.has(req.community)) {
          if (req.expanded) state.expanded.add(req.community);
          else state.expanded.delete(req.community);
        }
        const view = buildViewTransfer(state, req.includeSphere === true);
        scope.postMessage({ id: req.id, ok: true, type: "view", view }, transferListFor(view));
        return;
      }
      if (req.type === "expandForNode") {
        const idx = state.nodeIndexById.get(req.nodeId);
        let community: string | null = null;
        if (idx !== undefined) {
          community = state.nodes[idx].communityName;
          state.expanded.add(community);
        }
        const view = buildViewTransfer(state, req.includeSphere === true);
        scope.postMessage(
          { id: req.id, ok: true, type: "expandForNode", view, found: idx !== undefined, community },
          transferListFor(view),
        );
        return;
      }
      if (req.type === "setSphereEnabled") {
        const view = buildViewTransfer(state, req.enabled);
        scope.postMessage({ id: req.id, ok: true, type: "view", view }, transferListFor(view));
        return;
      }
      if (req.type === "search") {
        const res = searchNodes(state, req.filters);
        scope.postMessage({ id: req.id, ok: true, type: "search", total: res.total, matches: res.matches });
        return;
      }
      if (req.type === "trace") {
        const res = traceNode(state, req.nodeId, req.direction, req.depth);
        scope.postMessage({ id: req.id, ok: true, type: "trace", ...res });
        return;
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      scope.postMessage({ id: req.id, ok: false, error: msg });
    }
  };
}

/**
 * In-process shim for `graphWorkerBootstrap` when `Worker` or `URL.createObjectURL`
 * is unavailable (e.g. `bun:test` or strict CSP hosts). Schedules delivery via
 * `setTimeout(0)` so caller APIs remain non-blocking and async.
 */
export function createInProcessGraphWorker(): {
  onmessage: ((event: { data: WorkerResponse }) => void) | null;
  postMessage(request: WorkerRequest): void;
  terminate(): void;
} {
  let terminated = false;
  const host = {
    onmessage: null as ((event: { data: WorkerResponse }) => void) | null,
    postMessage(request: WorkerRequest): void {
      if (terminated) return;
      setTimeout(() => {
        if (terminated) return;
        workerScope.onmessage?.({ data: request });
      }, 0);
    },
    terminate(): void {
      terminated = true;
      host.onmessage = null;
      workerScope.onmessage = null;
    },
  };
  const workerScope: WorkerScopeLike = {
    onmessage: null,
    postMessage(response: WorkerResponse): void {
      if (terminated) return;
      host.onmessage?.({ data: response });
    },
  };
  graphWorkerBootstrap(workerScope);
  return host;
}

export type { GraphCommunity };
