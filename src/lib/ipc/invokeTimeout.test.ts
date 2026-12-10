// ft-3b404cb4: the exported invoke used to never time out.
import { afterEach, describe, expect, it, vi } from "vitest";
import { RUN_TIMEOUT_MARKER } from "../async/deferral";

vi.mock("@tauri-apps/api/core", () => ({
  // A backend call that never answers (hung gh / git / mavi / ssh).
  invoke: vi.fn(() => new Promise(() => {})),
}));

afterEach(() => {
  vi.useRealTimers();
});

describe("ft-3b404cb4 the exported invoke has a deadline", () => {
  it("a never-resolving GitHub call settles (rejects) within 10 minutes of fake time", async () => {
    vi.useFakeTimers();
    const { invoke } = await import("./invoke");
    let settled: "pending" | "resolved" | "rejected" = "pending";
    invoke("cmd_github_context", { repoPath: "/r" }).then(
      () => (settled = "resolved"),
      () => (settled = "rejected"),
    );
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(settled).toBe("rejected");
  });

  it("keeps the 60 s exact deadline for cmd_github_context over the 30 s cmd_github_ prefix", async () => {
    vi.useFakeTimers();
    const { invoke } = await import("./invoke");
    let error: unknown = null;
    invoke("cmd_github_context", { repoPath: "/r" }).catch((e) => {
      error = e;
    });
    await vi.advanceTimersByTimeAsync(59_999);
    expect(error).toBeNull();
    await vi.advanceTimersByTimeAsync(2);
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toBe("The request timed out after 60 s without an answer");
  });

  it.each([
    "cmd_github_pr_view",
    "cmd_devmap_build",
    "cmd_manvi_steward_status",
    "cmd_mavi_list",
    "cmd_mavi_file_diff",
    "cmd_ssh_probe",
  ])("bounds %s by a 30 s prefix deadline with human-readable copy and no raw command id", async (cmd) => {
    vi.useFakeTimers();
    const { invoke } = await import("./invoke");
    let error: unknown = null;
    invoke(cmd, { repoPath: "/r" }).catch((e) => {
      error = e;
    });
    await vi.advanceTimersByTimeAsync(29_999);
    expect(error).toBeNull();
    await vi.advanceTimersByTimeAsync(2);
    expect(error).toBeInstanceOf(Error);
    const message = (error as Error).message;
    expect(message).toBe("The request timed out after 30 s without an answer");
    expect(message).toContain(RUN_TIMEOUT_MARKER);
    expect(message).not.toContain("cmd_");
  });

  it("allows callers to opt out with deadlineMs: Infinity (e.g. interactive file picker)", async () => {
    vi.useFakeTimers();
    const { invoke } = await import("./invoke");
    let settled = false;
    invoke("cmd_mavi_pick_files", { defaultDir: null }, { deadlineMs: Infinity }).then(
      () => {
        settled = true;
      },
      () => {
        settled = true;
      },
    );
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(settled).toBe(false);
  });

  it("exempts maviClient.pickFiles from the default cmd_mavi_ timeout", async () => {
    vi.useFakeTimers();
    const { maviClient } = await import("../mavi/client");
    let settled = false;
    maviClient.pickFiles("/repo").then(
      () => {
        settled = true;
      },
      () => {
        settled = true;
      },
    );
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(settled).toBe(false);
  });
});
