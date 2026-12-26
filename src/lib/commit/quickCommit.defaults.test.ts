// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";

const state = writable<{
  currentPath: string | null;
  generation: number;
  currentBranch: string | null;
  statuses: { is_conflicted: boolean }[];
  selectedCommitSession?: string;
}>({
  currentPath: "/r/app",
  generation: 4,
  currentBranch: "main",
  statuses: [{ is_conflicted: false }],
  selectedCommitSession: "auto",
});
const terminalSessionsStore = writable<
  Array<{
    key: string;
    repoPath: string;
    label: string;
    launcher?: string;
    status: string;
    sessionId?: string;
    title?: string;
    isActive?: boolean;
    close: () => Promise<void>;
  }>
>([]);
const commitDraft = writable("feat: draft");
const fakeRepoStore = Object.assign(
  { subscribe: state.subscribe },
  {
    commitDraft,
    quickCommit: vi.fn(
      async (
        _message: string,
        _shown?: unknown,
        _noVerify?: boolean,
        _sessionContext?: unknown,
      ) => ({ ok: true }) as const,
    ),
    setAmending: vi.fn(),
    setError: vi.fn(),
  },
);
const askText = vi.fn(async (_options: unknown) => "feat: typed" as string | null);

vi.mock("../stores/repoStore", () => ({ repoStore: fakeRepoStore }));
vi.mock("../stores/modalStore", () => ({ askText: (options: unknown) => askText(options) }));
vi.mock("../terminal/sessionRegistry", () => ({ terminalSessions: terminalSessionsStore }));

const { noteTemplate } = await import("./commitTemplate");
const { defaultQuickCommitDeps, promptQuickCommit } = await import("./quickCommit");

beforeEach(() => {
  fakeRepoStore.quickCommit.mockClear();
  fakeRepoStore.setAmending.mockClear();
  fakeRepoStore.setError.mockClear();
  askText.mockClear();
  commitDraft.set("feat: draft");
  state.set({
    currentPath: "/r/app",
    generation: 4,
    currentBranch: "main",
    statuses: [{ is_conflicted: false }],
    selectedCommitSession: "auto",
  });
  terminalSessionsStore.set([]);
});

describe("the real dependencies behind Quick Commit", () => {
  it("reads the repository state together with the unsent draft", () => {
    const deps = defaultQuickCommitDeps();
    expect(deps.getState()).toMatchObject({
      currentPath: "/r/app",
      generation: 4,
      currentBranch: "main",
      commitDraft: "feat: draft",
    });
  });

  it("doesn't offer an unedited commit template as the message", () => {
    noteTemplate("Why:\nRefs:");
    commitDraft.set("Why:\nRefs:");
    expect(defaultQuickCommitDeps().getState().commitDraft).toBe("");
  });

  it("routes each side effect to the store that owns it", async () => {
    const deps = defaultQuickCommitDeps();
    await deps.askMessage({
      title: "t",
      message: "m",
      placeholder: "p",
      initialValue: "i",
      confirmLabel: "c",
    });
    expect(askText).toHaveBeenCalledWith(expect.objectContaining({ title: "t", initialValue: "i" }));
    await deps.commitAll("feat: x");
    expect(fakeRepoStore.quickCommit).toHaveBeenCalledWith("feat: x");
    deps.setDraft("draft");
    expect(get(commitDraft)).toBe("draft");
    deps.setAmending(true);
    expect(fakeRepoStore.setAmending).toHaveBeenCalledWith(true);
    deps.setError("boom");
    expect(fakeRepoStore.setError).toHaveBeenCalledWith("boom");
  });

  it("commits what was typed and clears the draft when run end to end on the real wiring", async () => {
    const outcome = await promptQuickCommit();
    expect(outcome).toEqual({ ok: true });
    expect(askText).toHaveBeenCalledWith(expect.objectContaining({ initialValue: "feat: draft" }));
    expect(fakeRepoStore.quickCommit).toHaveBeenCalledWith("feat: typed");
    expect(get(commitDraft)).toBe("");
    expect(fakeRepoStore.setAmending).toHaveBeenCalledWith(false);
  });

  it("leaves the draft alone when the dialog is cancelled", async () => {
    askText.mockResolvedValueOnce(null);
    const outcome = await promptQuickCommit();
    expect(outcome).toEqual({ ok: false });
    expect(fakeRepoStore.quickCommit).not.toHaveBeenCalled();
    expect(get(commitDraft)).toBe("feat: draft");
  });

  it("forwards the selected checkout sessionContext on quickCommit and honors unattributed override", async () => {
    terminalSessionsStore.set([
      {
        key: "t1",
        repoPath: "/r/app",
        label: "Claude",
        launcher: "claude",
        status: "running",
        sessionId: "sess-quick-1",
        title: "add feature",
        isActive: true,
        close: async () => {},
      },
      {
        key: "t2",
        repoPath: "/r/app",
        label: "Codex",
        launcher: "codex",
        status: "running",
        sessionId: "sess-quick-2",
        title: "fix tests",
        isActive: false,
        close: async () => {},
      },
    ]);

    await promptQuickCommit();
    expect(fakeRepoStore.quickCommit).toHaveBeenCalledWith("feat: typed", null, false, {
      sessionId: "sess-quick-1",
      actorKind: "claude",
      summary: "add feature",
    });

    fakeRepoStore.quickCommit.mockClear();
    state.update((s) => ({ ...s, selectedCommitSession: "sess-quick-2" }));
    await promptQuickCommit();
    expect(fakeRepoStore.quickCommit).toHaveBeenCalledWith("feat: typed", null, false, {
      sessionId: "sess-quick-2",
      actorKind: "codex",
      summary: "fix tests",
    });

    fakeRepoStore.quickCommit.mockClear();
    state.update((s) => ({ ...s, selectedCommitSession: "unattributed" }));
    await promptQuickCommit();
    expect(fakeRepoStore.quickCommit).toHaveBeenCalledWith("feat: typed");
  });
});
