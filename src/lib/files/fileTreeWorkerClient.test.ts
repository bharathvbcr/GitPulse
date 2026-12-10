import { describe, expect, it, vi } from "vitest";
import { fileTreeBuildCount, recordFileTreeBuild } from "./fileTree";
import {
  bindFileTreeWorkerScope,
  createFileTreeWorkerHandler,
  type FileTreeWorkerRequest,
  type FileTreeWorkerResponse,
  type WorkerScopeLike,
} from "./fileTree.worker";
import {
  createFileTreeWorkerClient,
  FILE_TREE_WORKER_THRESHOLD,
  type WorkerLike,
} from "./fileTreeWorkerClient";

interface QueuedMessage {
  request: FileTreeWorkerRequest;
  deliver: () => void;
}

class FakeWorker implements WorkerLike {
  onmessage: ((event: MessageEvent<FileTreeWorkerResponse>) => void) | null = null;
  onerror: ((event: Event | ErrorEvent) => void) | null = null;
  onmessageerror: ((event: MessageEvent) => void) | null = null;
  terminated = false;
  posted: FileTreeWorkerRequest[] = [];
  queued: QueuedMessage[] = [];
  private readonly handle = createFileTreeWorkerHandler();
  private readonly throwOnPost: boolean;

  constructor(options: { throwOnPost?: boolean } = {}) {
    this.throwOnPost = options.throwOnPost ?? false;
  }

  postMessage(message: FileTreeWorkerRequest): void {
    this.posted.push(message);
    if (this.throwOnPost) {
      throw new Error("DataCloneError: simulated postMessage failure");
    }
    const response = this.handle(message);
    this.queued.push({
      request: message,
      deliver: () => {
        if (this.terminated) return;
        this.onmessage?.({ data: response } as unknown as MessageEvent<FileTreeWorkerResponse>);
      },
    });
  }

  deliverNext(): void {
    this.queued.shift()?.deliver();
  }

  deliverAt(index: number): void {
    const [item] = this.queued.splice(index, 1);
    item?.deliver();
  }

  triggerError(): void {
    this.onerror?.(new Event("error"));
  }

  triggerMessageError(): void {
    this.onmessageerror?.({} as MessageEvent);
  }

  terminate(): void {
    this.terminated = true;
  }
}

describe("createFileTreeWorkerHandler", () => {
  it("builds once, retains the tree, and re-flattens without rebuilding", () => {
    const handle = createFileTreeWorkerHandler();
    expect(handle({ type: "flatten", id: 1, collapsed: [] })).toEqual({
      type: "result",
      id: 1,
      rows: [],
      builds: 0,
    });

    const built = handle({
      type: "build",
      id: 2,
      paths: ["src/a.ts", "src/sub/b.ts", "README.md"],
      collapsed: [],
    });
    expect(built.builds).toBe(1);
    expect(built.rows.map((r) => r.path)).toEqual([
      "README.md",
      "src",
      "src/a.ts",
      "src/sub",
      "src/sub/b.ts",
    ]);

    const flattened = handle({
      type: "flatten",
      id: 3,
      collapsed: ["src"],
    });
    expect(flattened.builds).toBe(0);
    expect(flattened.rows.map((r) => r.path)).toEqual(["README.md", "src"]);
  });

  it("binds a worker scope to post back handled messages", () => {
    const posted: FileTreeWorkerResponse[] = [];
    const scope: WorkerScopeLike = {
      onmessage: null,
      postMessage(msg) {
        posted.push(msg);
      },
    };
    bindFileTreeWorkerScope(scope);
    expect(scope.onmessage).not.toBeNull();
    scope.onmessage?.({
      data: { type: "build", id: 7, paths: ["a/b.ts"], collapsed: [] },
    } as unknown as MessageEvent<FileTreeWorkerRequest>);
    expect(posted).toHaveLength(1);
    expect(posted[0]?.id).toBe(7);
    expect(posted[0]?.builds).toBe(1);
    expect(posted[0]?.rows.map((r) => r.path)).toEqual(["a", "a/b.ts"]);
  });
});

describe("createFileTreeWorkerClient", () => {
  it("exports a positive offload threshold", () => {
    expect(FILE_TREE_WORKER_THRESHOLD).toBeGreaterThanOrEqual(1_000);
  });

  it("builds and flattens via the worker and forwards build counts", async () => {
    const fake = new FakeWorker();
    const client = createFileTreeWorkerClient({ createWorker: () => fake });

    const before = fileTreeBuildCount();
    const buildPromise = client.buildAndFlatten(["src/a.ts", "README.md"], []);
    expect(fake.posted).toHaveLength(1);
    expect(fake.posted[0]?.type).toBe("build");
    fake.deliverNext();

    const rows = await buildPromise;
    expect(rows?.map((r) => r.path)).toEqual(["README.md", "src", "src/a.ts"]);
    // FakeWorker runs in-process (calling buildFileTree once) AND the client
    // forwards msg.builds (1), so verify the forwarded delta explicitly via a
    // stub worker that does not invoke buildFileTree on the main thread.
    expect(fileTreeBuildCount()).toBeGreaterThan(before);

    const beforeFlatten = fileTreeBuildCount();
    const flattenPromise = client.flatten(["src"]);
    expect(fake.posted).toHaveLength(2);
    expect(fake.posted[1]?.type).toBe("flatten");
    fake.deliverNext();

    const collapsedRows = await flattenPromise;
    expect(collapsedRows?.map((r) => r.path)).toEqual(["README.md", "src"]);
    expect(fileTreeBuildCount()).toBe(beforeFlatten);

    client.terminate();
    expect(fake.terminated).toBe(true);
  });

  it("forwards remote worker build counts exactly once per build", async () => {
    const stub: WorkerLike = {
      onmessage: null,
      onerror: null,
      onmessageerror: null,
      postMessage(msg) {
        const builds = msg.type === "build" ? 1 : 0;
        stub.onmessage?.({
          data: { type: "result", id: msg.id, rows: [], builds },
        } as unknown as MessageEvent<FileTreeWorkerResponse>);
      },
      terminate: vi.fn(),
    };

    const client = createFileTreeWorkerClient({ createWorker: () => stub });
    const before = fileTreeBuildCount();
    await client.buildAndFlatten(["a.ts"], []);
    expect(fileTreeBuildCount() - before).toBe(1);

    await client.flatten([]);
    expect(fileTreeBuildCount() - before).toBe(1);

    recordFileTreeBuild(0);
    expect(fileTreeBuildCount() - before).toBe(1);
    client.terminate();
  });

  it("discards stale out-of-order responses when superseded", async () => {
    const fake = new FakeWorker();
    const client = createFileTreeWorkerClient({ createWorker: () => fake });

    const first = client.buildAndFlatten(["old/a.ts"], []);
    const second = client.buildAndFlatten(["new/b.ts"], []);

    // Superseded request resolves immediately to null.
    expect(await first).toBeNull();

    // Deliver the newer response first, then the stale response out of order.
    fake.deliverAt(1);
    expect((await second)?.map((r) => r.path)).toEqual(["new", "new/b.ts"]);

    // Late delivery of the stale response is ignored cleanly.
    fake.deliverAt(0);
    client.terminate();
  });

  it("cancels in-flight requests on cancelPending and ignores late replies", async () => {
    const fake = new FakeWorker();
    const client = createFileTreeWorkerClient({ createWorker: () => fake });

    const pending = client.buildAndFlatten(["src/a.ts"], []);
    client.cancelPending();
    expect(await pending).toBeNull();

    // Delivering the cancelled message later should not throw.
    fake.deliverNext();
    client.terminate();
  });

  it("terminates the worker cleanly on unmount and ignores post-terminate calls", async () => {
    const fake = new FakeWorker();
    const createWorker = vi.fn(() => fake);
    const client = createFileTreeWorkerClient({ createWorker });

    const inflight = client.buildAndFlatten(["src/a.ts"], []);
    client.terminate();

    expect(fake.terminated).toBe(true);
    expect(await inflight).toBeNull();
    expect(await client.buildAndFlatten(["src/b.ts"], [])).toBeNull();
    expect(await client.flatten([])).toBeNull();
    expect(createWorker).toHaveBeenCalledTimes(1);
  });

  it("falls back synchronously when Worker is unavailable (Node/SSR)", async () => {
    // Vitest runs in the Node environment where global `Worker` is undefined.
    expect(typeof Worker).toBe("undefined");
    const client = createFileTreeWorkerClient();

    expect(await client.flatten([])).toEqual([]);

    const before = fileTreeBuildCount();
    const built = await client.buildAndFlatten(["src/a.ts", "src/b.ts"], []);
    expect(built?.map((r) => r.path)).toEqual(["src", "src/a.ts", "src/b.ts"]);
    expect(fileTreeBuildCount() - before).toBe(1);

    const collapsed = await client.flatten(["src"]);
    expect(collapsed?.map((r) => r.path)).toEqual(["src"]);
    expect(fileTreeBuildCount() - before).toBe(1);

    client.terminate();
  });

  it("falls back synchronously when worker construction throws", async () => {
    const client = createFileTreeWorkerClient({
      createWorker: () => {
        throw new Error("SecurityError: worker blocked");
      },
    });

    const rows = await client.buildAndFlatten(["a/b.ts"], []);
    expect(rows?.map((r) => r.path)).toEqual(["a", "a/b.ts"]);
    client.terminate();
  });

  it("recovers via synchronous fallback when postMessage throws", async () => {
    const fake = new FakeWorker({ throwOnPost: true });
    const client = createFileTreeWorkerClient({ createWorker: () => fake });

    const rows = await client.buildAndFlatten(["a/b.ts"], []);
    expect(fake.terminated).toBe(true);
    expect(rows?.map((r) => r.path)).toEqual(["a", "a/b.ts"]);
    client.terminate();
  });

  it("recovers via synchronous fallback when the worker emits an error during flatten", async () => {
    const fake = new FakeWorker();
    const client = createFileTreeWorkerClient({ createWorker: () => fake });

    const buildPromise = client.buildAndFlatten(["src/a.ts", "src/b.ts"], []);
    fake.deliverNext();
    expect((await buildPromise)?.map((r) => r.path)).toEqual([
      "src",
      "src/a.ts",
      "src/b.ts",
    ]);

    const flattenPromise = client.flatten(["src"]);
    fake.triggerError();

    expect(fake.terminated).toBe(true);
    expect((await flattenPromise)?.map((r) => r.path)).toEqual(["src"]);

    // Subsequent calls continue on the synchronous fallback cleanly.
    expect((await client.flatten([]))?.map((r) => r.path)).toEqual([
      "src",
      "src/a.ts",
      "src/b.ts",
    ]);
    client.terminate();
  });

  it("recovers via synchronous fallback on messageerror", async () => {
    const fake = new FakeWorker();
    const client = createFileTreeWorkerClient({ createWorker: () => fake });

    const buildPromise = client.buildAndFlatten(["docs/readme.md"], []);
    fake.triggerMessageError();

    expect(fake.terminated).toBe(true);
    expect((await buildPromise)?.map((r) => r.path)).toEqual([
      "docs",
      "docs/readme.md",
    ]);
    client.terminate();
  });
});
