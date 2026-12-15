import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { Repository } from "../workbench/client";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

const { default: WorkQueuePanel } = await import("./WorkQueuePanel.svelte");
const { verifyWorkQueueCombined } = await import("../workbench/workQueue");

const SAMPLE_REPOS: Repository[] = [
  {
    id: "repo-1",
    revision: 1,
    updated_at: 1_700_000_000,
    name: "frontend",
    identity_key: "frontend-key",
    remote_url: null,
  },
];

const ALL_8_WORK_QUEUE_METHODS = [
  "enqueueWorkQueue",
  "acquireWorkQueue",
  "getWorkQueue",
  "listWorkQueue",
  "transitionQueueMember",
  "verifyWorkQueueCombined",
  "sweepWorkQueue",
  "cancelWorkQueue",
] as const;

describe("WorkQueuePanel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("renders cross-repository work queue controls with manual per-repository publication badge", () => {
    const body = render(WorkQueuePanel, {
      props: {
        repositories: SAMPLE_REPOS,
        active: true,
      },
    }).body;
    expect(body).toContain('data-testid="work-queue-panel"');
    expect(body).toContain("Cross-repository work queue");
    expect(body).toContain('data-testid="work-queue-publication-badge"');
    expect(body).toContain("Manual per-repository publication");
    expect(body).toContain('data-testid="work-queue-enqueue-btn"');
  });

  it("wires all 8 workQueue methods and mounts inside TaskBoard alongside WavePanel", () => {
    const panelSrc = readFileSync(new URL("./WorkQueuePanel.svelte", import.meta.url), "utf8");
    for (const method of ALL_8_WORK_QUEUE_METHODS) {
      expect(panelSrc, `missing ${method}`).toContain(method);
    }

    const boardSrc = readFileSync(new URL("./TaskBoard.svelte", import.meta.url), "utf8");
    expect(boardSrc).toContain("<WavePanel");
    expect(boardSrc).toContain("<WorkQueuePanel");
    expect(boardSrc).toContain('data-testid="task-queue-toggle"');
  });

  it("keeps publication fixed to manual_per_repository during combined verification", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        item: {
          id: "q-1",
          revision: 4,
          title: "Release batch",
          state: "passed",
          concurrency_limit: 2,
          active_timeout_seconds: 600,
          elapsed_timeout_seconds: 3600,
          lease_order: ["member-1"],
          leased_at: 1_700_000_000,
          finished_at: 1_700_000_100,
          publication: "manual_per_repository",
          reason: "",
          verification: {
            verified_at: 1_700_000_100,
            ok: true,
            publication: "manual_per_repository",
            results: [],
          },
          created_at: 1_700_000_000,
          updated_at: 1_700_000_100,
          members: [],
        },
      }),
    );

    const verified = await verifyWorkQueueCombined({
      id: "q-1",
      expected_revision: 3,
      results: [{ member_id: "member-1", ok: true, summary: "ok" }],
    });
    expect(verified.publication).toBe("manual_per_repository");
    const callPayload = JSON.parse(invokeMock.mock.calls[0][1].input);
    expect(callPayload.publication).toBe("manual_per_repository");
  });
});
