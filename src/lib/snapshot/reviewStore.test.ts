import { get } from "svelte/store";
import { render } from "svelte/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import HistoryView from "../components/HistoryView.svelte";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import {
  clearQuarantineReview,
  extractQuarantineId,
  openQuarantineReview,
  setImportedReview,
  snapshotReviewStore,
} from "./reviewStore";
import type { SnapshotReview } from "./types";

function makeReview(overrides: Partial<SnapshotReview> = {}): SnapshotReview {
  return {
    id: "abcdef012345-1",
    lane: "feature/x",
    quarantine_ref: "refs/gitpulse/quarantine/abcdef012345-1/feature/x",
    manifest: {
      format_version: 1,
      source_repo_fingerprint: "f".repeat(40),
      lane: "feature/x",
      base_oid: "b".repeat(40),
      tip_oid: "a".repeat(40),
      created_at: "2026-11-19T00:00:00.000Z",
      files_changed: 1,
    },
    merge_base: "b".repeat(40),
    files: [{ path: "src/lib.rs", status: "A", old_mode: "000000", new_mode: "100644" }],
    files_total: 1,
    files_truncated: false,
    risks: [],
    highest_severity: null,
    secrets: { status: "scanned", findings: [] },
    diff: "diff --git a/src/lib.rs b/src/lib.rs\n+pub fn f() {}",
    diff_truncated: false,
    ...overrides,
  };
}

afterEach(() => {
  clearQuarantineReview();
  vi.restoreAllMocks();
});

describe("snapshotReviewStore", () => {
  it("extracts snapshot ids from quarantine refs and bare ids", () => {
    expect(extractQuarantineId("refs/gitpulse/quarantine/abc123-1/feat/x")).toBe("abc123-1");
    expect(extractQuarantineId("  refs/gitpulse/quarantine/abc123-1/main  ")).toBe("abc123-1");
    expect(extractQuarantineId("abc123-1")).toBe("abc123-1");
  });

  it("opens History -> Diff on setImportedReview", () => {
    const surface = vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(() => {});
    const tab = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    const review = makeReview();

    setImportedReview("/repo/one", review);

    expect(get(snapshotReviewStore)).toEqual({
      open: true,
      repoPath: "/repo/one",
      activeId: "abcdef012345-1",
      preferredBranch: "feature/x",
      sourceThreadKey: null,
      initialReview: review,
    });
    expect(surface).toHaveBeenCalledWith("repository");
    expect(tab).toHaveBeenCalledWith("history", "diff");
  });

  it("opens History -> Diff with thread context on openQuarantineReview", async () => {
    const surface = vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(() => {});
    const tab = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    const open = vi.spyOn(repoStore, "openRepo").mockResolvedValue(true);

    const ok = await openQuarantineReview("/repo/two", "refs/gitpulse/quarantine/deadbeef-2/fix/y", "target-branch", {
      threadKey: "thread-9",
    });

    expect(ok).toBe(true);
    expect(open).toHaveBeenCalledWith("/repo/two");
    expect(get(snapshotReviewStore)).toEqual({
      open: true,
      repoPath: "/repo/two",
      activeId: "deadbeef-2",
      preferredBranch: "target-branch",
      sourceThreadKey: "thread-9",
      initialReview: null,
    });
    expect(surface).toHaveBeenCalledWith("repository");
    expect(tab).toHaveBeenCalledWith("history", "diff");
  });

  it("clears state on clearQuarantineReview", async () => {
    vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(() => {});
    vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    vi.spyOn(repoStore, "openRepo").mockResolvedValue(true);
    await openQuarantineReview("/repo/two", "deadbeef-2");
    clearQuarantineReview();
    expect(get(snapshotReviewStore).open).toBe(false);
    expect(get(snapshotReviewStore).activeId).toBeNull();
  });

  it("switches an inactive repository tab to active and mounts SnapshotQuarantinePanel in HistoryView", async () => {
    await repoStore.openRepo("/repo/alpha", { allowBroken: true, activate: true });
    await repoStore.openRepo("/repo/beta", { allowBroken: true, activate: false });
    try {
      expect(get(repoStore).currentPath).toBe("/repo/alpha");
      interfaceStore.setGlobalSurface("agents");

      const ok = await openQuarantineReview(
        "/repo/beta",
        "refs/gitpulse/quarantine/deadbeef-1/feat/beta",
        "feat/beta",
        { threadKey: "thread-cross-1" },
      );

      expect(ok).toBe(true);
      expect(get(repoStore).currentPath).toBe("/repo/beta");
      expect(get(repoStore).activeTab).toBe("history");
      expect(get(repoStore).viewSections.history).toBe("diff");
      expect(get(interfaceStore).globalSurface).toBe("repository");

      const loadStub = async () => ({ default: (() => null) as never });
      const { body } = render(HistoryView, {
        props: { loadReflog: loadStub, loadSuspects: loadStub },
      });
      expect(body).toContain("Snapshot quarantine review");
      expect(body).not.toContain("Select a file to view its diff");
    } finally {
      while (get(repoStore).openTabs.length > 0) {
        await repoStore.closeActiveTab();
      }
    }
  });

  it("refuses to open quarantine review when an unopened repository fails to open", async () => {
    const surface = vi.spyOn(interfaceStore, "setGlobalSurface");
    const tab = vi.spyOn(repoStore, "setActiveTab");
    const open = vi.spyOn(repoStore, "openRepo").mockResolvedValue(false);

    const ok = await openQuarantineReview("/repo/missing", "deadbeef-3");

    expect(ok).toBe(false);
    expect(open).toHaveBeenCalledWith("/repo/missing");
    expect(get(snapshotReviewStore).open).toBe(false);
    expect(surface).not.toHaveBeenCalled();
    expect(tab).not.toHaveBeenCalled();
  });

  it("fails closed when concurrent openRepo preemption leaves another repo active", async () => {
    const originalOpenRepo = repoStore.openRepo.bind(repoStore);
    await originalOpenRepo("/repo/alpha", { allowBroken: true, activate: true });
    try {
      const surface = vi.spyOn(interfaceStore, "setGlobalSurface");
      const tab = vi.spyOn(repoStore, "setActiveTab");
      const openSpy = vi.spyOn(repoStore, "openRepo").mockImplementationOnce(async (path: string) => {
        await originalOpenRepo("/repo/epsilon", { allowBroken: true, activate: true });
        await originalOpenRepo(path, { allowBroken: true, activate: false });
        return true;
      });

      const ok = await openQuarantineReview("/repo/delta", "5555-5");

      expect(openSpy).toHaveBeenCalledWith("/repo/delta");
      expect(ok).toBe(false);
      expect(get(repoStore).currentPath).toBe("/repo/epsilon");
      expect(get(snapshotReviewStore).open).toBe(false);
      expect(get(snapshotReviewStore).repoPath).toBeNull();
      expect(surface).not.toHaveBeenCalled();
      expect(tab).not.toHaveBeenCalled();
    } finally {
      while (get(repoStore).openTabs.length > 0) {
        await repoStore.closeActiveTab();
      }
    }
  });
});
