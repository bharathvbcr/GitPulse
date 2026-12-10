import { describe, expect, it } from "vitest";
import { createDiffSelection, type DiffSelectionSpec } from "./diffSelection";
import type { RepoSession } from "./storeTypes";

function harness(answer: (cmd: string, args: Record<string, unknown>) => Promise<unknown>) {
  let session = {
    id: "t1",
    generation: 1,
    path: "/repo",
    selectedFilePath: null,
    selectedCommitId: null,
    selectedIsStaged: false,
    selectedIgnoreWhitespace: true,
    selectedDiff: null,
    viewSections: { history: "list" },
    activeTab: "work",
  } as unknown as RepoSession;
  let epoch = 0;
  const applied: Partial<RepoSession>[] = [];
  const calls: Array<[string, Record<string, unknown>]> = [];
  const sel = createDiffSelection({
    invoke: (async (cmd: string, args: Record<string, unknown>) => {
      calls.push([cmd, args]);
      return answer(cmd, args);
    }) as never,
    activeSession: () => session,
    applyToSession: (_id, _gen, patch) => {
      const next = typeof patch === "function" ? patch(session) : patch;
      applied.push(next);
      session = { ...session, ...next };
      return true;
    },
    openEpoch: () => epoch,
  });
  return { sel, applied, calls, navigate: () => (epoch += 1), session: () => session };
}

const payload = { text: "diff", truncated: false, truncation_reason: null };
const base: DiffSelectionSpec = {
  read: (invoke, repoPath) => invoke("cmd_get_commit_diff", { repoPath, commitId: "abc" }),
  filePath: null, commitId: "abc", isStaged: false, kind: "commit", history: "never",
};

describe("createDiffSelection", () => {
  it("fetches, selects, and leaves the tab alone when history is never", async () => {
    const h = harness(async () => payload);
    await h.sel.select(base);
    expect(h.calls).toEqual([["cmd_get_commit_diff", { repoPath: "/repo", commitId: "abc" }]]);
    const last = h.applied.at(-1)!;
    expect(last).toMatchObject({ selectedCommitId: "abc", selectedDiff: "diff", selectionKind: "commit", selectedDiffPending: false });
    expect(last.activeTab).toBeUndefined();
  });

  it("a worktree read carries and records the session's whitespace preference", async () => {
    const h = harness(async () => payload);
    await h.sel.select({ ...base, read: (invoke, repoPath, ignoreWhitespace) => invoke("cmd_get_file_diff", { repoPath, filePath: "a.ts", isStaged: false, ignoreWhitespace }), filePath: "a.ts", commitId: null, kind: "file", history: "unlessNavigated", worktree: true });
    expect(h.calls[0][1]).toMatchObject({ ignoreWhitespace: true });
    expect(h.applied.at(-1)).toMatchObject({ selectedIgnoreWhitespace: true, activeTab: "history" });
  });

  it("unlessNavigated drops the tab switch when the user navigated meanwhile; always keeps it", async () => {
    for (const [history, expected] of [["unlessNavigated", undefined], ["always", "history"]] as const) {
      let release!: () => void;
      const h = harness(() => new Promise((r) => { release = () => r(payload); }));
      const pending = h.sel.select({ ...base, history });
      h.navigate();
      release();
      await pending;
      expect(h.applied.at(-1)!.activeTab).toBe(expected);
    }
  });

  it("drops a superseded answer, success or failure", async () => {
    const resolvers: Array<(v: unknown) => void> = [];
    const rejecters: Array<(e: unknown) => void> = [];
    const h = harness(() => new Promise((res, rej) => { resolvers.push(res); rejecters.push(rej); }));
    const first = h.sel.select(base);
    const second = h.sel.select({ ...base, commitId: "def", read: (invoke, repoPath) => invoke("cmd_get_commit_diff", { repoPath, commitId: "def" }) });
    rejecters[0](new Error("late failure"));
    resolvers[1](payload);
    await Promise.all([first, second]);
    expect(h.session().selectedCommitId).toBe("def");
    expect(h.session().selectedDiffError ?? null).toBeNull();
  });

  it("a failure clears the diff and reports on the selection; supersede orphans an in-flight read", async () => {
    const h = harness(async () => { throw new Error("boom"); });
    await h.sel.select(base);
    expect(h.session().selectedDiff).toBeNull();
    expect(String((h.session() as { selectedDiffError?: string }).selectedDiffError)).toContain("boom");

    let release!: () => void;
    const g = harness(() => new Promise((r) => { release = () => r(payload); }));
    const pending = g.sel.select(base);
    g.sel.supersede();
    release();
    await pending;
    expect(g.session().selectedDiff).toBeNull();
  });

  it("tracks redaction metadata, revealSecrets opt-in, and resets revealed state on new selection", async () => {
    const h = harness(async (_cmd, args) => {
      if ((args as { revealSecrets?: boolean } | undefined)?.revealSecrets) {
        return { text: "raw secret diff", truncated: false, truncation_reason: null, redacted: false, redaction_count: 0 };
      }
      return { text: "masked [REDACTED] diff", truncated: false, truncation_reason: null, redacted: true, redaction_count: 2 };
    });

    await h.sel.select(base);
    expect(h.session().selectedDiff).toBe("masked [REDACTED] diff");
    expect(h.session().selectedDiffRedacted).toBe(true);
    expect(h.session().selectedDiffRedactionCount).toBe(2);
    expect(h.session().selectedDiffSecretsRevealed).toBe(false);

    await h.sel.select({
      ...base,
      revealSecrets: true,
      read: (invoke, repoPath) =>
        invoke("cmd_get_commit_diff", { repoPath, commitId: "abc", revealSecrets: true }),
    });
    expect(h.session().selectedDiff).toBe("raw secret diff");
    expect(h.session().selectedDiffRedacted).toBe(false);
    expect(h.session().selectedDiffRedactionCount).toBe(0);
    expect(h.session().selectedDiffSecretsRevealed).toBe(true);

    // Selecting a different commit resets revealed state back to masked.
    await h.sel.select({
      ...base,
      commitId: "def",
      read: (invoke, repoPath) => invoke("cmd_get_commit_diff", { repoPath, commitId: "def" }),
    });
    expect(h.session().selectedDiff).toBe("masked [REDACTED] diff");
    expect(h.session().selectedDiffRedacted).toBe(true);
    expect(h.session().selectedDiffSecretsRevealed).toBe(false);
  });

  it("clears revealed diff and reveal state immediately before a slow mask or selection switch finishes", async () => {
    let releaseSlow!: (value: unknown) => void;
    let holdNext = false;
    const h = harness((_cmd, args) => {
      if (holdNext) {
        holdNext = false;
        return new Promise((resolve) => {
          releaseSlow = resolve;
        });
      }
      if ((args as { revealSecrets?: boolean } | undefined)?.revealSecrets) {
        return Promise.resolve({
          text: "raw secret diff",
          truncated: false,
          truncation_reason: null,
          redacted: false,
          redaction_count: 0,
        });
      }
      return Promise.resolve({
        text: "masked [REDACTED] diff",
        truncated: false,
        truncation_reason: null,
        redacted: true,
        redaction_count: 1,
      });
    });

    // Reveal secrets on commit "abc".
    await h.sel.select({
      ...base,
      revealSecrets: true,
      read: (invoke, repoPath) =>
        invoke("cmd_get_commit_diff", { repoPath, commitId: "abc", revealSecrets: true }),
    });
    expect(h.session().selectedDiff).toBe("raw secret diff");
    expect(h.session().selectedDiffSecretsRevealed).toBe(true);

    // 1. Slow "Mask secrets" refetch for the same selection must immediately clear raw secrets.
    holdNext = true;
    const maskPending = h.sel.select({ ...base, revealSecrets: false });
    expect(h.session().selectedDiff).toBeNull();
    expect(h.session().selectedDiffSecretsRevealed).toBe(false);
    expect(h.session().selectedDiffPending).toBe(true);
    releaseSlow({
      text: "masked [REDACTED] diff",
      truncated: false,
      truncation_reason: null,
      redacted: true,
      redaction_count: 1,
    });
    await maskPending;
    expect(h.session().selectedDiff).toBe("masked [REDACTED] diff");
    expect(h.session().selectedDiffRedacted).toBe(true);

    // Re-reveal secrets on commit "abc".
    await h.sel.select({
      ...base,
      revealSecrets: true,
      read: (invoke, repoPath) =>
        invoke("cmd_get_commit_diff", { repoPath, commitId: "abc", revealSecrets: true }),
    });
    expect(h.session().selectedDiff).toBe("raw secret diff");
    expect(h.session().selectedDiffSecretsRevealed).toBe(true);

    // 2. Slow selection change to commit "def" must immediately clear old revealed secrets.
    holdNext = true;
    const switchPending = h.sel.select({
      ...base,
      commitId: "def",
      read: (invoke, repoPath) => invoke("cmd_get_commit_diff", { repoPath, commitId: "def" }),
    });
    expect(h.session().selectedDiff).toBeNull();
    expect(h.session().selectedDiffSecretsRevealed).toBe(false);
    expect(h.session().selectedDiffPending).toBe(true);
    releaseSlow({
      text: "other diff",
      truncated: false,
      truncation_reason: null,
      redacted: false,
      redaction_count: 0,
    });
    await switchPending;
    expect(h.session().selectedDiff).toBe("other diff");
    expect(h.session().selectedDiffSecretsRevealed).toBe(false);
  });
});
