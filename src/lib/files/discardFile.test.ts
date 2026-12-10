import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { confirmAndDiscardFile } from "./discardFile";
import { maviStore } from "../mavi/store.svelte";
import { askConfirm } from "../stores/modalStore";
import { reportFailure } from "../stores/mutationOutcome";
import { repoStore, type RepoState } from "../stores/repoStore";

vi.mock("../stores/modalStore", () => ({
  askConfirm: vi.fn(),
}));

vi.mock("../stores/mutationOutcome", () => ({
  reportFailure: vi.fn(),
}));

function makeState(patch: Partial<RepoState> = {}): RepoState {
  return {
    ...get(repoStore),
    activeTabId: "tab-1",
    currentPath: "/repo",
    selectionKind: "file",
    selectedCommitId: null,
    selectedIsStaged: false,
    selectedFilePath: null,
    statuses: [],
    ...patch,
  };
}

function mockRepoStoreState(sequence: RepoState[]) {
  let index = 0;
  return vi.spyOn(repoStore, "subscribe").mockImplementation((run) => {
    const state = sequence[Math.min(index, sequence.length - 1)];
    index += 1;
    run(state);
    return () => {};
  });
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.mocked(askConfirm).mockReset();
  vi.mocked(reportFailure).mockReset();
});

describe("confirmAndDiscardFile", () => {
  it("captures repository target before prompting and discards with it on confirm", async () => {
    const order: string[] = [];
    const target = { tabId: "tab-1", path: "/repo" };
    mockRepoStoreState([makeState()]);
    vi.spyOn(repoStore, "captureTarget").mockImplementation(() => {
      order.push("captureTarget");
      return target;
    });
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([]);
    vi.mocked(askConfirm).mockImplementation(async (opts) => {
      order.push("askConfirm");
      expect(opts.title).toBe("Discard changes");
      expect(opts.message).toContain("src/app.ts");
      expect(opts.message).toContain("cannot be undone");
      expect(opts.destructive).toBe(true);
      return true;
    });
    const discard = vi.spyOn(repoStore, "discardChanges").mockImplementation(async () => {
      order.push("discardChanges");
      return { ok: true };
    });

    const outcome = await confirmAndDiscardFile("src/app.ts");

    expect(outcome).toEqual({ ok: true });
    expect(order).toEqual(["captureTarget", "askConfirm", "discardChanges"]);
    expect(discard).toHaveBeenCalledWith("src/app.ts", target);
    expect(reportFailure).toHaveBeenCalledWith({ ok: true }, "Couldn't discard the changes");
  });

  it("warns when an active Mavi thread is editing the target file", async () => {
    const target = { tabId: "tab-1", path: "/repo" };
    mockRepoStoreState([makeState()]);
    vi.spyOn(repoStore, "captureTarget").mockReturnValue(target);
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([
      { path: "src/app.ts", key: "t-old", title: "Finished thread", working: false },
      { path: "src/app.ts", key: "t-live", title: "Refactor auth", working: true },
    ]);
    vi.mocked(askConfirm).mockResolvedValue(false);
    const discard = vi.spyOn(repoStore, "discardChanges");

    const outcome = await confirmAndDiscardFile("src/app.ts");

    expect(outcome).toEqual({ ok: false });
    expect(askConfirm).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Discard changes",
        message:
          'The Mavi thread "Refactor auth" is editing src/app.ts right now. Discard all uncommitted changes to it anyway? This cannot be undone, and the agent may write to it again.',
      }),
    );
    expect(discard).not.toHaveBeenCalled();
    expect(reportFailure).not.toHaveBeenCalled();
  });

  it("uses standard copy when Mavi edits for the file are not actively working", async () => {
    const target = { tabId: "tab-1", path: "/repo" };
    mockRepoStoreState([makeState()]);
    vi.spyOn(repoStore, "captureTarget").mockReturnValue(target);
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([
      { path: "src/app.ts", key: "t-idle", title: "Idle thread", working: false },
    ]);
    vi.mocked(askConfirm).mockResolvedValue(false);

    await confirmAndDiscardFile("src/app.ts");

    expect(askConfirm).toHaveBeenCalledWith(
      expect.objectContaining({
        message: "Discard all uncommitted changes to src/app.ts? This cannot be undone.",
      }),
    );
  });

  it("uses an explicit pre-captured target when provided", async () => {
    const explicit = { tabId: "tab-palette", path: "/repo-a" };
    mockRepoStoreState([makeState({ currentPath: "/repo-b" })]);
    const capture = vi.spyOn(repoStore, "captureTarget");
    const touched = vi.spyOn(maviStore, "touchedIn").mockReturnValue([]);
    vi.mocked(askConfirm).mockResolvedValue(true);
    const discard = vi.spyOn(repoStore, "discardChanges").mockResolvedValue({ ok: true });

    await confirmAndDiscardFile("README.md", { target: explicit, repoPath: "/repo-a" });

    expect(capture).not.toHaveBeenCalled();
    expect(touched).toHaveBeenCalledWith("/repo-a");
    expect(discard).toHaveBeenCalledWith("README.md", explicit);
  });

  it("reports backend failures through reportFailure without advancing selection", async () => {
    const target = { tabId: "tab-1", path: "/repo" };
    const before = makeState({
      selectedFilePath: "src/a.ts",
      statuses: [
        { path: "src/a.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 2, deletions: 0 },
        { path: "src/b.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 },
      ],
    });
    mockRepoStoreState([before]);
    vi.spyOn(repoStore, "captureTarget").mockReturnValue(target);
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([]);
    vi.mocked(askConfirm).mockResolvedValue(true);
    const failed = { ok: false as const, error: "File write policy refused path", surfaced: false };
    vi.spyOn(repoStore, "discardChanges").mockResolvedValue(failed);
    const selectDiff = vi.spyOn(repoStore, "selectFileDiff");
    const selectPath = vi.spyOn(repoStore, "selectFilePath");

    const outcome = await confirmAndDiscardFile("src/a.ts");

    expect(outcome).toEqual(failed);
    expect(reportFailure).toHaveBeenCalledWith(failed, "Couldn't discard the changes");
    expect(selectDiff).not.toHaveBeenCalled();
    expect(selectPath).not.toHaveBeenCalled();
  });

  it("advances the open diff to the next remaining file after discarding the active unstaged file", async () => {
    const target = { tabId: "tab-1", path: "/repo" };
    const before = makeState({
      selectedFilePath: "src/a.ts",
      statuses: [
        { path: "src/a.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 2, deletions: 0 },
        { path: "src/b.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 },
      ],
    });
    const after = makeState({
      selectedFilePath: "src/a.ts",
      statuses: [
        { path: "src/b.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 },
      ],
    });
    mockRepoStoreState([before, after]);
    vi.spyOn(repoStore, "captureTarget").mockReturnValue(target);
    vi.spyOn(repoStore, "targetIsActive").mockReturnValue(true);
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([]);
    vi.mocked(askConfirm).mockResolvedValue(true);
    vi.spyOn(repoStore, "discardChanges").mockResolvedValue({ ok: true });
    const selectDiff = vi.spyOn(repoStore, "selectFileDiff").mockResolvedValue(undefined as never);

    await confirmAndDiscardFile("src/a.ts");

    expect(selectDiff).toHaveBeenCalledWith("src/b.ts", false);
  });

  it("clears the open diff when the last remaining unstaged file is discarded", async () => {
    const target = { tabId: "tab-1", path: "/repo" };
    const before = makeState({
      selectedFilePath: "src/only.ts",
      statuses: [
        { path: "src/only.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 2, deletions: 0 },
      ],
    });
    const after = makeState({
      selectedFilePath: "src/only.ts",
      statuses: [],
    });
    mockRepoStoreState([before, after]);
    vi.spyOn(repoStore, "captureTarget").mockReturnValue(target);
    vi.spyOn(repoStore, "targetIsActive").mockReturnValue(true);
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([]);
    vi.mocked(askConfirm).mockResolvedValue(true);
    vi.spyOn(repoStore, "discardChanges").mockResolvedValue({ ok: true });
    const selectPath = vi.spyOn(repoStore, "selectFilePath").mockImplementation(() => {});

    await confirmAndDiscardFile("src/only.ts");

    expect(selectPath).toHaveBeenCalledWith(null);
  });
});
