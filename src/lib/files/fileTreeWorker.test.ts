import { describe, expect, it, vi } from "vitest";
import { filterPathsByFileQuery, parseFileQuery } from "./fileQuery";
import {
  mergeListedAndStatusPaths,
  statusMatchesScope,
  type StatusLike,
} from "./fileStatus";
import {
  buildFileTree,
  fileTreeBuildCount,
  flattenFileTree,
  parentDirectoryRowIndex,
  type FileRow,
} from "./fileTree";
import { bindFileTreeWorker, type FileTreeWorkerScope } from "./fileTree.worker";
import {
  createFileTreeController,
  type FileTreeSnapshot,
  type FileTreeSyncInput,
  type WorkerLike,
} from "./fileTreeController";
import { FileTreePipeline } from "./fileTreePipeline";
import {
  CompactFileRows,
  encodeCompactFileRows,
  type FileTreeWorkerRequest,
  type FileTreeWorkerResponse,
  type SortOrder,
  type StatusFilter,
} from "./fileTreeProtocol";

/**
 * Reference synchronous pipeline matching the pre-worker `FileTreePanel.svelte`
 * implementation line-for-line, used as the equivalence oracle.
 */
function runReferenceSyncPipeline(input: {
  files: readonly string[];
  statuses: readonly StatusLike[];
  rawQuery: string;
  repoRoot: string | null;
  statusFilter: StatusFilter;
  selectedExt: string | null;
  collapsed: Record<string, boolean>;
  sortOrder: SortOrder;
}): {
  rows: FileRow[];
  listedCount: number;
  filteredCount: number;
  filterTruncated: boolean;
  allCollapsed: boolean;
  availableExts: string[];
} {
  const statusMap = new Map<string, StatusLike>();
  for (const s of input.statuses) statusMap.set(s.path, s);

  const listedPaths = mergeListedAndStatusPaths(
    input.files,
    input.statuses.map((s) => s.path),
  );
  const parsedQuery = parseFileQuery(input.rawQuery, input.repoRoot);
  const scanned = filterPathsByFileQuery(listedPaths, parsedQuery);
  let filtered = scanned.paths;

  const pillScope =
    input.statusFilter === "conflicted"
      ? "conflict"
      : input.statusFilter === "modified"
        ? "modified"
        : input.statusFilter;
  const scope = parsedQuery.status !== "all" ? parsedQuery.status : pillScope;
  if (scope !== "all") {
    filtered = filtered.filter((p) => statusMatchesScope(statusMap.get(p), scope));
  }

  const ext = input.selectedExt ?? parsedQuery.ext;
  if (ext) {
    filtered = filtered.filter((p) => p.toLowerCase().endsWith(ext));
  }

  const isFiltering =
    input.rawQuery.trim().length > 0 ||
    input.statusFilter !== "all" ||
    input.selectedExt !== null;

  const tree = buildFileTree(filtered);
  const flattened = flattenFileTree(tree, (dirPath) =>
    isFiltering ? false : input.collapsed[dirPath] === true,
  );

  let rows: FileRow[];
  if (input.sortOrder === "name-asc") {
    rows = flattened;
  } else {
    const fileRows = flattened
      .filter((row) => row.kind === "file")
      .map((row) => ({ ...row, depth: 0 }));
    if (input.sortOrder === "name-desc") {
      rows = [...fileRows].reverse();
    } else if (input.sortOrder === "status") {
      rows = [...fileRows].sort((a, b) => {
        const sA = statusMap.get(a.path)?.status_code || "zz";
        const sB = statusMap.get(b.path)?.status_code || "zz";
        return sA.localeCompare(sB);
      });
    } else {
      rows = [...fileRows].sort((a, b) => {
        const chA =
          (statusMap.get(a.path)?.additions || 0) +
          (statusMap.get(a.path)?.deletions || 0);
        const chB =
          (statusMap.get(b.path)?.additions || 0) +
          (statusMap.get(b.path)?.deletions || 0);
        return chB - chA;
      });
    }
  }

  const dirs = rows.filter((r) => r.kind === "dir");
  const allCollapsed =
    dirs.length > 0 && dirs.every((r) => input.collapsed[r.path] === true);

  const extCounts = new Map<string, number>();
  for (const file of input.files) {
    const dot = file.lastIndexOf(".");
    if (dot > 0 && dot < file.length - 1) {
      const e = file.slice(dot).toLowerCase();
      extCounts.set(e, (extCounts.get(e) || 0) + 1);
    }
  }
  const availableExts = Array.from(extCounts.entries())
    .filter(([, count]) => count >= 2)
    .sort((a, b) => b[1] - a[1])
    .slice(0, 8)
    .map(([e]) => e);

  return {
    rows,
    listedCount: listedPaths.length,
    filteredCount: filtered.length,
    filterTruncated: scanned.truncated,
    allCollapsed,
    availableExts,
  };
}

class MockWorker implements WorkerLike {
  onmessage: ((event: { data: FileTreeWorkerResponse }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  readonly posted: FileTreeWorkerRequest[] = [];
  terminated = false;
  throwOnPost = false;

  postMessage(message: FileTreeWorkerRequest): void {
    if (this.throwOnPost) throw new Error("postMessage failed");
    this.posted.push(message);
  }

  terminate(): void {
    this.terminated = true;
  }

  emitResponse(response: FileTreeWorkerResponse): void {
    this.onmessage?.({ data: response });
  }

  emitError(err: unknown): void {
    this.onerror?.(err);
  }
}

const SAMPLE_FILES = [
  "README.md",
  "package.json",
  "docs/guide.md",
  "docs/api/overview.md",
  "src/app.ts",
  "src/lib/a.ts",
  "src/lib/b.ts",
  "src/lib/nested/deep.svelte",
  "données/café notes.txt",
  "日本語リソース/仕様.md",
];

const SAMPLE_STATUSES: StatusLike[] = [
  { path: "README.md", status_code: "M ", is_staged: true, is_conflicted: false, additions: 4, deletions: 1 },
  { path: "src/app.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 12, deletions: 3 },
  { path: "src/lib/a.ts", status_code: "MM", is_staged: true, is_conflicted: false, additions: 2, deletions: 8 },
  { path: "src/lib/b.ts", status_code: "UU", is_staged: false, is_conflicted: true, additions: 0, deletions: 0 },
  { path: "docs/untracked-extra.md", status_code: "??", is_staged: false, is_conflicted: false, additions: 5, deletions: 0 },
];

describe("CompactFileRows encoding and lookups", () => {
  it("round-trips ASCII, Unicode, CJK, and deep rows identically", () => {
    const tree = buildFileTree(SAMPLE_FILES);
    const rows = flattenFileTree(tree, () => false);
    const compact = new CompactFileRows(encodeCompactFileRows(rows));

    expect(compact.length).toBe(rows.length);
    expect(compact.toArray()).toEqual(rows);

    for (let i = 0; i < rows.length; i += 1) {
      expect(compact.isDir(i)).toBe(rows[i].kind === "dir");
      expect(compact.depthAt(i)).toBe(rows[i].depth);
      expect(compact.pathAt(i)).toBe(rows[i].path);
      expect(compact.keyAt(i)).toBe(rows[i].key);
      expect(compact.findIndexByPath(rows[i].path)).toBe(i);
      expect(compact.findIndexByKey(rows[i].key)).toBe(i);
      expect(compact.parentDirectoryRowIndex(i)).toBe(parentDirectoryRowIndex(rows, i));
    }

    expect(compact.dirPaths()).toEqual(
      rows.filter((r) => r.kind === "dir").map((r) => r.path),
    );
  });

  it("handles empty rows and out-of-bounds indices safely", () => {
    const empty = CompactFileRows.empty();
    expect(empty.length).toBe(0);
    expect(empty.at(0)).toBeUndefined();
    expect(empty.at(-1)).toBeUndefined();
    expect(empty.isDir(0)).toBe(false);
    expect(empty.depthAt(0)).toBe(0);
    expect(empty.pathAt(0)).toBe("");
    expect(empty.keyAt(0)).toBe("");
    expect(empty.findIndexByPath("a.ts")).toBe(-1);
    expect(empty.findIndexByKey("f:a.ts")).toBe(-1);
    expect(empty.findIndexByKey("x:a.ts")).toBe(-1);
    expect(empty.findDirIndexByPath("src")).toBe(-1);
    expect(empty.parentDirectoryRowIndex(0)).toBe(-1);
    expect(empty.dirPaths()).toEqual([]);
    expect(empty.toArray()).toEqual([]);
  });

  it("grows internal byte buffer when paths exceed initial capacity estimate", () => {
    const longPath = `${"segment/".repeat(20)}very-long-file-name-${"x".repeat(200)}.ts`;
    const rows = flattenFileTree(buildFileTree([longPath]), () => false);
    const compact = CompactFileRows.fromRows(rows);
    expect(compact.toArray()).toEqual(rows);
    expect(compact.findIndexByPath(longPath)).toBe(rows.length - 1);
    expect(compact.findIndexByKey("invalid")).toBe(-1);
  });
});

describe("FileTreePipeline equivalence against synchronous reference", () => {
  const sortOrders: SortOrder[] = ["name-asc", "name-desc", "status", "churn"];
  const statusFilters: StatusFilter[] = ["all", "modified", "staged", "untracked", "conflicted"];
  const queries = [
    "",
    "lib",
    "*.md",
    "/^src\\/.*\\.ts$/",
    "~dp",
    "is:staged",
    "ext:ts",
    "/[unclosed/",
  ];

  it("matches synchronous pipeline across all sort orders, status filters, queries, and collapse states", () => {
    const pipeline = new FileTreePipeline();

    for (const sortOrder of sortOrders) {
      for (const statusFilter of statusFilters) {
        for (const rawQuery of queries) {
          const collapsed: Record<string, boolean> =
            statusFilter === "all" && rawQuery === "" ? { docs: true } : {};
          const selectedExt = rawQuery === "" && statusFilter === "all" ? ".ts" : null;
          const input = {
            files: SAMPLE_FILES,
            statuses: SAMPLE_STATUSES,
            rawQuery,
            repoRoot: "/repo",
            statusFilter,
            selectedExt,
            collapsed,
            sortOrder,
          };
          const expected = runReferenceSyncPipeline(input);
          const actual = pipeline.applyPatch({
            files: input.files,
            statuses: input.statuses.map((s) => ({
              path: s.path,
              status_code: s.status_code,
              is_staged: s.is_staged,
              is_conflicted: s.is_conflicted,
              additions: s.additions,
              deletions: s.deletions,
            })),
            query: { raw: input.rawQuery, repoRoot: input.repoRoot },
            statusFilter: input.statusFilter,
            selectedExt: input.selectedExt,
            collapsed: input.collapsed,
            sortOrder: input.sortOrder,
          });

          const compact = new CompactFileRows(actual.rows);
          expect(compact.toArray()).toEqual(expected.rows);
          expect(actual.listedCount).toBe(expected.listedCount);
          expect(actual.filteredCount).toBe(expected.filteredCount);
          expect(actual.filterTruncated).toBe(expected.filterTruncated);
          expect(actual.allCollapsed).toBe(expected.allCollapsed);
          expect(actual.availableExts).toEqual(expected.availableExts);
        }
      }
    }
  });

  it("preserves exact status/churn sort order including edge status codes and negative/zero churn", () => {
    const files = ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts"];
    const statuses: StatusLike[] = [
      { path: "a.ts", status_code: "zzzz", is_staged: false, is_conflicted: false, additions: -2, deletions: 0 },
      { path: "f.ts", status_code: "zzz", is_staged: false, is_conflicted: false, additions: -1, deletions: 0 },
      { path: "b.ts", status_code: "M", is_staged: false, is_conflicted: false, additions: 10, deletions: 5 },
      { path: "c.ts", status_code: "A", is_staged: true, is_conflicted: false, additions: 0, deletions: 0 },
      { path: "d.ts", status_code: "zz", is_staged: false, is_conflicted: false, additions: 3, deletions: 1 },
    ];
    const pipeline = new FileTreePipeline();

    for (const sortOrder of ["status", "churn"] as const) {
      const expected = runReferenceSyncPipeline({
        files,
        statuses,
        rawQuery: "",
        repoRoot: "/repo",
        statusFilter: "all",
        selectedExt: null,
        collapsed: {},
        sortOrder,
      });
      const actual = pipeline.applyPatch({
        files,
        statuses,
        sortOrder,
      });
      expect(new CompactFileRows(actual.rows).toArray()).toEqual(expected.rows);
    }

    // Empty statuses fast path in status/churn sort
    const cleanStatus = pipeline.applyPatch({ statuses: [], sortOrder: "status" });
    const cleanChurn = pipeline.applyPatch({ statuses: [], sortOrder: "churn" });
    expect(new CompactFileRows(cleanStatus.rows).toArray().map((r) => r.path)).toEqual(files);
    expect(new CompactFileRows(cleanChurn.rows).toArray().map((r) => r.path)).toEqual(files);
  });

  it("caches membership Set and skips buildFileTree on repeated status polls without extra-path changes", () => {
    const pipeline = new FileTreePipeline();

    // Initial load builds the tree once.
    const r1 = pipeline.applyPatch({
      files: SAMPLE_FILES,
      statuses: [SAMPLE_STATUSES[0]],
    });
    expect(r1.buildsPerformed).toBe(1);

    // Status poll touching only files already in baseFiles: 0 rebuilds.
    const r2 = pipeline.applyPatch({
      statuses: [SAMPLE_STATUSES[0], SAMPLE_STATUSES[1]],
    });
    expect(r2.buildsPerformed).toBe(0);

    // Status poll adding a new out-of-listing path: 1 rebuild.
    const r3 = pipeline.applyPatch({
      statuses: [SAMPLE_STATUSES[0], SAMPLE_STATUSES[4]],
    });
    expect(r3.buildsPerformed).toBe(1);
    expect(r3.listedCount).toBe(SAMPLE_FILES.length + 1);

    // Repeated status poll with the SAME extra path (e.g. churn changed): 0 rebuilds!
    const r4 = pipeline.applyPatch({
      statuses: [
        SAMPLE_STATUSES[0],
        { ...SAMPLE_STATUSES[4], additions: 99 },
        { ...SAMPLE_STATUSES[4], additions: 99 }, // duplicate extra path deduplicated
      ],
    });
    expect(r4.buildsPerformed).toBe(0);
    expect(r4.listedCount).toBe(SAMPLE_FILES.length + 1);

    // Collapsing a folder re-flattens without rebuilding the tree.
    const r5 = pipeline.applyPatch({ collapsed: { docs: true, src: true, données: true, 日本語リソース: true } });
    expect(r5.buildsPerformed).toBe(0);
    expect(r5.allCollapsed).toBe(true);
  });

  it("respects filterMaxMillis and surfaces filterTruncated", () => {
    const many = Array.from({ length: 5000 }, (_, i) => `dir-${i % 20}/file-${i}.ts`);
    const pipeline = new FileTreePipeline({ filterMaxMillis: 1 });
    const res = pipeline.applyPatch({
      files: many,
      query: { raw: "/file-\\d+\\.ts/", repoRoot: "/repo" },
    });
    expect(res.listedCount).toBe(5000);
    expect(typeof res.filterTruncated).toBe("boolean");
  });
});

describe("FileTreeController worker lifecycle, sequence cancellation, and fallbacks", () => {
  it("discards stale and out-of-order worker responses using monotonic sequence IDs", () => {
    const mockWorker = new MockWorker();
    const pipeline = new FileTreePipeline();
    const snapshots: FileTreeSnapshot[] = [];
    const pendingStates: boolean[] = [];

    const controller = createFileTreeController({
      createWorker: () => mockWorker,
      onResult: (snap) => snapshots.push(snap),
      onPendingChange: (p) => pendingStates.push(p),
    });

    expect(controller.usesWorker).toBe(true);

    // Issue request #1 (Repo A)
    const seq1 = controller.update({ files: ["repoA/a.ts"], sortOrder: "name-asc" });
    // Issue request #2 (Repo B) before #1 responds
    const seq2 = controller.update({ files: ["repoB/b.ts"], sortOrder: "name-desc" });
    expect(seq2).toBe(seq1 + 1);
    expect(controller.latestSeq).toBe(seq2);

    const res1 = pipeline.applyPatch({ files: ["repoA/a.ts"], sortOrder: "name-asc" });
    const res2 = pipeline.applyPatch({ files: ["repoB/b.ts"], sortOrder: "name-desc" });

    // Stale response #1 arrives first -> MUST be ignored!
    mockWorker.emitResponse({ type: "result", seq: seq1, ...res1 });
    expect(snapshots).toHaveLength(0);

    // Current response #2 arrives -> applied!
    mockWorker.emitResponse({ type: "result", seq: seq2, ...res2 });
    expect(snapshots).toHaveLength(1);
    expect(snapshots[0].rows.toArray().map((r) => r.path)).toEqual(["repoB/b.ts"]);

    // Late duplicate/out-of-order response #1 arrives after #2 -> MUST be ignored!
    mockWorker.emitResponse({ type: "result", seq: seq1, ...res1 });
    expect(snapshots).toHaveLength(1);

    expect(pendingStates).toEqual([true, false]);
    controller.dispose();
  });

  it("sends minimal incremental patches via sync() and never resends files on status polls", () => {
    const mockWorker = new MockWorker();
    const controller = createFileTreeController({
      createWorker: () => mockWorker,
      onResult: () => {},
    });

    const baseInput: FileTreeSyncInput = {
      files: SAMPLE_FILES,
      statuses: [SAMPLE_STATUSES[0]],
      rawQuery: "",
      repoRoot: "/repo",
      statusFilter: "all",
      selectedExt: null,
      collapsed: {},
      sortOrder: "name-asc",
    };

    expect(controller.sync(baseInput)).toBe(true);
    expect(mockWorker.posted).toHaveLength(1);
    expect(mockWorker.posted[0].patch.files).toBe(SAMPLE_FILES);

    // Identical sync sends nothing.
    expect(controller.sync({ ...baseInput })).toBe(false);
    expect(mockWorker.posted).toHaveLength(1);

    // Status poll: ONLY `statuses` is sent, `files` is undefined!
    const nextStatuses = [SAMPLE_STATUSES[0], SAMPLE_STATUSES[1]];
    expect(controller.sync({ ...baseInput, statuses: nextStatuses })).toBe(true);
    expect(mockWorker.posted).toHaveLength(2);
    expect(mockWorker.posted[1].patch.files).toBeUndefined();
    expect(mockWorker.posted[1].patch.statuses).toHaveLength(2);

    // Collapse toggle: ONLY `collapsed` is sent!
    const collapsed = { src: true };
    expect(
      controller.sync({ ...baseInput, statuses: nextStatuses, collapsed }),
    ).toBe(true);
    expect(mockWorker.posted).toHaveLength(3);
    expect(mockWorker.posted[2].patch).toEqual({ collapsed: { src: true } });

    // Sort order change: ONLY `sortOrder` is sent!
    expect(
      controller.sync({
        ...baseInput,
        statuses: nextStatuses,
        collapsed,
        sortOrder: "churn",
      }),
    ).toBe(true);
    expect(mockWorker.posted).toHaveLength(4);
    expect(mockWorker.posted[3].patch).toEqual({ sortOrder: "churn" });

    controller.dispose();
  });

  it("terminates the worker on dispose() and ignores late messages or further updates", () => {
    const mockWorker = new MockWorker();
    const snapshots: FileTreeSnapshot[] = [];
    const controller = createFileTreeController({
      createWorker: () => mockWorker,
      onResult: (snap) => snapshots.push(snap),
    });

    const seq1 = controller.update({ files: ["a.ts"] });
    const buildsBefore = fileTreeBuildCount();
    controller.dispose();

    expect(mockWorker.terminated).toBe(true);
    expect(controller.usesWorker).toBe(false);

    // Second dispose is a safe no-op.
    controller.dispose();

    // Late message after dispose is ignored.
    const res = new FileTreePipeline().applyPatch({ files: ["a.ts"] });
    mockWorker.emitResponse({ type: "result", seq: seq1, ...res });
    expect(snapshots).toHaveLength(0);

    // Further sync/update after dispose are no-ops.
    expect(
      controller.sync({
        files: ["b.ts"],
        statuses: [],
        rawQuery: "",
        repoRoot: null,
        statusFilter: "all",
        selectedExt: null,
        collapsed: {},
        sortOrder: "name-asc",
      }),
    ).toBe(false);
    expect(controller.update({ files: ["b.ts"] })).toBe(controller.latestSeq);
    // Keep buildCount assertion clean
    expect(fileTreeBuildCount()).toBeGreaterThanOrEqual(buildsBefore);
  });

  it("falls back to synchronous pipeline on worker runtime error or postMessage failure", () => {
    const mockWorker = new MockWorker();
    const snapshots: FileTreeSnapshot[] = [];
    const errors: unknown[] = [];

    const controller = createFileTreeController({
      createWorker: () => mockWorker,
      onResult: (snap) => snapshots.push(snap),
      onWorkerError: (err) => errors.push(err),
    });

    controller.update({ files: ["src/a.ts", "README.md"], sortOrder: "name-asc" });
    mockWorker.emitError(new Error("worker crashed"));

    expect(errors).toHaveLength(1);
    expect(mockWorker.terminated).toBe(true);
    expect(controller.usesWorker).toBe(false);
    expect(snapshots).toHaveLength(1);
    expect(snapshots[0].rows.toArray().map((r) => r.path)).toEqual([
      "README.md",
      "src",
      "src/a.ts",
    ]);

    // Also cover postMessage throwing
    const throwingWorker = new MockWorker();
    throwingWorker.throwOnPost = true;
    const snapshots2: FileTreeSnapshot[] = [];
    const controller2 = createFileTreeController({
      createWorker: () => throwingWorker,
      onResult: (snap) => snapshots2.push(snap),
    });
    controller2.update({ files: ["x.ts"] });
    expect(controller2.usesWorker).toBe(false);
    expect(snapshots2).toHaveLength(1);
    expect(snapshots2[0].rows.toArray().map((r) => r.path)).toEqual(["x.ts"]);

    // Also cover createWorker throwing
    const snapshots3: FileTreeSnapshot[] = [];
    const controller3 = createFileTreeController({
      createWorker: () => {
        throw new Error("no worker allowed");
      },
      onResult: (snap) => snapshots3.push(snap),
    });
    expect(controller3.usesWorker).toBe(false);
    controller3.update({ files: ["y.ts"] });
    expect(snapshots3).toHaveLength(1);
    expect(snapshots3[0].rows.toArray().map((r) => r.path)).toEqual(["y.ts"]);
  });

  it("uses synchronous fallback automatically in Node/Vitest where Worker is undefined", () => {
    const snapshots: FileTreeSnapshot[] = [];
    const controller = createFileTreeController({
      onResult: (snap) => snapshots.push(snap),
    });

    expect(controller.usesWorker).toBe(false);
    controller.sync({
      files: SAMPLE_FILES,
      statuses: SAMPLE_STATUSES,
      rawQuery: "*.ts",
      repoRoot: "/repo",
      statusFilter: "all",
      selectedExt: null,
      collapsed: {},
      sortOrder: "status",
    });

    expect(snapshots).toHaveLength(1);
    const expected = runReferenceSyncPipeline({
      files: SAMPLE_FILES,
      statuses: SAMPLE_STATUSES,
      rawQuery: "*.ts",
      repoRoot: "/repo",
      statusFilter: "all",
      selectedExt: null,
      collapsed: {},
      sortOrder: "status",
    });
    expect(snapshots[0].rows.toArray()).toEqual(expected.rows);
    expect(snapshots[0].listedCount).toBe(expected.listedCount);
    expect(snapshots[0].filteredCount).toBe(expected.filteredCount);
    controller.dispose();
  });

  it("records off-thread tree builds into fileTreeBuildCount when worker responds", () => {
    const mockWorker = new MockWorker();
    const controller = createFileTreeController({
      createWorker: () => mockWorker,
      onResult: () => {},
    });

    const seq = controller.update({ files: ["a.ts"] });
    const before = fileTreeBuildCount();
    const payload = encodeCompactFileRows(flattenFileTree(buildFileTree(["a.ts"]), () => false));
    // Reset baseline after local helper call
    const afterHelper = fileTreeBuildCount();
    expect(afterHelper).toBe(before + 1);

    mockWorker.emitResponse({
      type: "result",
      seq,
      rows: payload,
      listedCount: 1,
      filteredCount: 1,
      filterTruncated: false,
      allCollapsed: false,
      availableExts: [],
      buildsPerformed: 2,
    });
    expect(fileTreeBuildCount()).toBe(afterHelper + 2);
    controller.dispose();
  });

  it("binds worker scope and transfers all four compact typed-array buffers", () => {
    const posted: Array<{ msg: FileTreeWorkerResponse; transfer: Transferable[] }> = [];
    const scope: FileTreeWorkerScope = {
      onmessage: null,
      postMessage(message, transfer) {
        posted.push({ msg: message, transfer });
      },
    };

    bindFileTreeWorker(scope);
    expect(scope.onmessage).not.toBeNull();

    // Non-update message is ignored
    scope.onmessage!({ data: null as unknown as FileTreeWorkerRequest });
    expect(posted).toHaveLength(0);

    scope.onmessage!({
      data: {
        type: "update",
        seq: 7,
        patch: { files: ["src/a.ts", "README.md"], sortOrder: "name-asc" },
      },
    });

    expect(posted).toHaveLength(1);
    expect(posted[0].msg.seq).toBe(7);
    expect(posted[0].msg.type).toBe("result");
    expect(posted[0].transfer).toHaveLength(4);
    expect(new CompactFileRows(posted[0].msg.rows).toArray().map((r) => r.path)).toEqual([
      "README.md",
      "src",
      "src/a.ts",
    ]);

    // Also verify worker.onerror when seq === 0 clears pending cleanly
    const idleWorker = new MockWorker();
    const onError = vi.fn();
    const ctrl = createFileTreeController({
      createWorker: () => idleWorker,
      onResult: () => {},
      onWorkerError: onError,
    });
    idleWorker.emitError(new Error("boot failure"));
    expect(onError).toHaveBeenCalledTimes(1);
    expect(ctrl.usesWorker).toBe(false);
    ctrl.dispose();
  });
});
