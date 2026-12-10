import { describe, expect, it } from "vitest";
import {
  computeDiffDocument,
  computeUnifiedPatchModel,
  type DiffWorkerRequest,
  type DiffWorkerResponse,
} from "./diffWorker";
import {
  DiffRequestCancelledError,
  DiffWorkerClient,
  type WorkerLike,
} from "./diffWorkerClient";

const SAMPLE_DIFF = [
  "diff --git a/src/foo.ts b/src/foo.ts",
  "--- a/src/foo.ts",
  "+++ b/src/foo.ts",
  "@@ -1,2 +1,3 @@",
  " const a = 1;",
  "-const b = 2;",
  "+const b = 3;",
  "+const c = 4;",
].join("\n");

function createMockAsyncWorker(delayMs = 0): WorkerLike & { terminated: boolean } {
  const worker: WorkerLike & { terminated: boolean } = {
    onmessage: null,
    onerror: null,
    terminated: false,
    postMessage(req: DiffWorkerRequest) {
      setTimeout(() => {
        if (worker.terminated || !worker.onmessage) return;
        let response: DiffWorkerResponse;
        if (req.kind === "parseDiff") {
          response = {
            id: req.id,
            kind: "parseDiff",
            ok: true,
            result: computeDiffDocument(req.raw, req.maxLines),
          };
        } else {
          response = {
            id: req.id,
            kind: "parsePatch",
            ok: true,
            result: computeUnifiedPatchModel(req.patch),
          };
        }
        worker.onmessage({ data: response } as MessageEvent<DiffWorkerResponse>);
      }, delayMs);
    },
    terminate() {
      worker.terminated = true;
    },
  };
  return worker;
}

describe("DiffWorkerClient", () => {
  it("falls back to synchronous parsing when Worker is unavailable", async () => {
    const client = new DiffWorkerClient({ createWorker: () => null });
    expect(client.hasWorker).toBe(false);

    const { promise: diffPromise } = client.parseDiff(SAMPLE_DIFF, 10_000);
    const doc = await diffPromise;
    expect(doc.lines.length).toBeGreaterThan(0);
    expect(doc.outline.files).toHaveLength(1);
    expect(doc.outline.additions).toBe(2);
    expect(doc.outline.deletions).toBe(1);
    expect(doc.splitModel.rows.length).toBeGreaterThan(0);
    expect(doc.unifiedTones.length).toBe(doc.lines.length);

    const { promise: patchPromise } = client.parsePatch(SAMPLE_DIFF);
    const patchModel = await patchPromise;
    expect(patchModel.files).toHaveLength(1);
    expect(patchModel.files[0].hunks[0].startLineOffset).toBe(0);
    expect(patchModel.totalAdditions).toBe(2);
    expect(patchModel.totalDeletions).toBe(1);
  });

  it("completes async worker RPC round-trips and discards cancelled stale requests", async () => {
    const mockWorker = createMockAsyncWorker(5);
    const client = new DiffWorkerClient({ createWorker: () => mockWorker });
    expect(client.hasWorker).toBe(true);

    const first = client.parseDiff(SAMPLE_DIFF, 10_000);
    const second = client.parseDiff(SAMPLE_DIFF.replaceAll("foo.ts", "bar.ts"), 10_000);
    expect(second.id).toBeGreaterThan(first.id);

    // Cancel the first request before it resolves (rapid file switch).
    client.cancel(first.id);
    await expect(first.promise).rejects.toBeInstanceOf(DiffRequestCancelledError);

    const doc = await second.promise;
    expect(doc.outline.files[0]?.path).toBe("src/bar.ts");

    client.dispose();
    expect(mockWorker.terminated).toBe(true);
  });
});
