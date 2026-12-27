import { describe, expect, it, vi } from "vitest";
import { runBatchDiscard, runFileDiscard, type DiscardFlow } from "./discardFlow";
import type { DiscardConfirmDialog, DiscardPlan } from "./discardPreview";
import type { MutationOutcome } from "../repos/storeTypes";
import type { ToastInput } from "../stores/toastStore";

const target = { tabId: "1", path: "/r/open" };
const plan: DiscardPlan = {
  checkout: "/r/open",
  files: [{ path: "a b.txt", kind: "modified", token: "t1" }],
  left: [],
};

function flow(over: Partial<DiscardFlow> = {}, listed: DiscardPlan = plan) {
  const store = {
    captureTarget: vi.fn(() => target),
    previewDiscard: vi.fn(async () => listed),
    discardShown: vi.fn(async () => ({
      ok: true as const,
      output: { discarded: 1, new_files: 0, stash_message: "m", stash_oid: "o", holds_staged: false, remaining: [] as string[] | null },
    })),
    setError: vi.fn<(message: string) => void>(),
    undoDiscard: vi.fn(async () => ({ ok: true })),
  };
  const ask = vi.fn(async () => true);
  const say = vi.fn();
  return { store, ask, say, run: () => runBatchDiscard({ store, ask, say, shownPath: "/r/open", newOnly: false, ...over }) };
}

describe("runBatchDiscard", () => {
  it("does nothing when the view shows another checkout than the open one", async () => {
    const f = flow({ shownPath: "/r/other" });
    await f.run();
    expect(f.store.previewDiscard).not.toHaveBeenCalled();
    expect(f.store.discardShown).not.toHaveBeenCalled();
    expect(f.ask).not.toHaveBeenCalled();
    expect(f.say).toHaveBeenCalledWith(expect.objectContaining({ kind: "warning" }));
  });

  it("discards exactly the listed files in the checkout they were listed in", async () => {
    const f = flow();
    await f.run();
    expect(f.store.previewDiscard).toHaveBeenCalledWith(false, target);
    expect(f.store.discardShown).toHaveBeenCalledWith(plan.files, target);
    expect(f.say).toHaveBeenCalledWith(expect.objectContaining({ kind: "success", duration: 0 }));
  });

  it("discards nothing when the person says no", async () => {
    const f = flow();
    f.ask.mockResolvedValue(false);
    await f.run();
    expect(f.store.discardShown).not.toHaveBeenCalled();
  });

  it("asks nothing and says why when every changed file is left", async () => {
    const f = flow({}, { ...plan, files: [], left: [{ path: "x", reason: "it has a merge conflict" }] });
    await f.run();
    expect(f.ask).not.toHaveBeenCalled();
    expect(f.say).toHaveBeenCalledWith({ kind: "info", message: "Nothing to discard.\n• x: it has a merge conflict" });
  });

  it("stops when the list or the agents cannot be read", async () => {
    const limit = flow();
    limit.store.previewDiscard.mockRejectedValue(new Error("201 files were selected, at most 200"));
    await limit.run();
    expect(limit.ask).not.toHaveBeenCalled();
    expect(limit.store.setError).toHaveBeenCalledWith(expect.stringContaining("200"));

    const agents = flow({ agentByPath: async () => Promise.reject(new Error("no store")) });
    await agents.run();
    expect(agents.ask).not.toHaveBeenCalled();
    expect(agents.store.discardShown).not.toHaveBeenCalled();
  });

  it("names what Git still lists as changed", async () => {
    const f = flow();
    f.store.discardShown.mockResolvedValue({
      ok: true,
      output: { discarded: 1, new_files: 0, stash_message: "m", stash_oid: "o", holds_staged: false, remaining: ["a b.txt"] },
    });
    await f.run();
    expect(f.say).toHaveBeenCalledWith({ kind: "warning", message: "Git still lists as changed: a b.txt" });
  });

  it("says why when the gate refuses, and claims nothing was discarded", async () => {
    const { toastStore } = await import("../stores/toastStore");
    const shown = vi.spyOn(toastStore, "error");
    const f = flow();
    f.store.discardShown.mockResolvedValue({
      ok: false,
      error: "Nothing was discarded. folder/.env: secret paths are never writable",
    } as never);
    await f.run();
    expect(shown).toHaveBeenCalledWith(expect.stringContaining("folder/.env"));
    expect(f.say).not.toHaveBeenCalled();
    shown.mockRestore();
  });

  it("says when the result could not be checked", async () => {
    const f = flow();
    f.store.discardShown.mockResolvedValue({
      ok: true,
      output: { discarded: 1, new_files: 0, stash_message: "m", stash_oid: "o", holds_staged: false, remaining: null },
    });
    await f.run();
    expect(f.say).toHaveBeenCalledWith(expect.objectContaining({ kind: "warning" }));
  });
});

describe("runFileDiscard", () => {
  const done = { discarded: 1, new_files: 0, stash_message: "m", stash_oid: "oid" as string | null, holds_staged: false, remaining: [] as string[] | null };

  function one(listed: DiscardPlan = plan, output = done) {
    const store = {
      captureTarget: vi.fn((): typeof target | null => target),
      previewDiscard: vi.fn(async () => listed),
      discardChangesBatch: vi.fn(async () => ({ ok: true as const, output })),
      discardChanges: vi.fn(async () => ({ ok: true })),
      undoDiscard: vi.fn(async (): Promise<{ ok: boolean; error?: string }> => ({ ok: true })),
      setError: vi.fn<(message: string) => void>(),
    };
    const ask = vi.fn(async (_dialog: DiscardConfirmDialog) => true);
    const say = vi.fn<(toast: ToastInput) => void>();
    const report = vi.fn((outcome: MutationOutcome) => outcome.ok);
    const agent = { title: "Refactor", working: true };
    return { store, ask, say, report, run: () => runFileDiscard({ store, ask, say, report, path: "a b.txt", agent }) };
  }

  it("discards into a stash entry, in the repository it asked about, and Undo pops that entry there", async () => {
    const f = one();
    await f.run();
    expect(f.store.previewDiscard).toHaveBeenCalledWith(false, target, "a b.txt");
    expect(f.store.captureTarget.mock.invocationCallOrder[0]).toBeLessThan(f.ask.mock.invocationCallOrder[0]);
    expect(f.ask.mock.calls[0][0].message).toContain('"Refactor"');
    expect(f.ask.mock.calls[0][0].message).not.toContain("cannot be undone");
    expect(f.store.discardChangesBatch).toHaveBeenCalledWith(plan.files, target);
    expect(f.store.discardChanges).not.toHaveBeenCalled();

    const action = f.say.mock.calls[0][0].action;
    expect(action?.label).toBe("Undo");
    expect(await action?.onClick()).toBe(true);
    expect(f.store.undoDiscard).toHaveBeenCalledWith("oid", target);
    f.store.undoDiscard.mockResolvedValue({ ok: false, error: "would be overwritten" });
    expect(await action?.onClick(), "the offer stays when it failed").toBe(false);
  });

  it("offers no Undo when the entry is not known, and keeps the message up", async () => {
    const f = one(plan, { ...done, stash_oid: null });
    await f.run();
    expect(f.say.mock.calls[0][0].action).toBeUndefined();
    expect(f.say.mock.calls[0][0].duration).toBe(0);
  });

  it("says why there is no way back before discarding a file Git cannot stash", async () => {
    const left = { ...plan, files: [], left: [{ path: "a b.txt", reason: "it has staged changes as well" }] };
    const f = one(left);
    await f.run();
    const { message } = f.ask.mock.calls[0][0];
    expect(message).toContain("This cannot be undone.");
    expect(message).toContain("it has staged changes as well");
    expect(message).toContain('"Refactor"');
    expect(f.store.discardChanges).toHaveBeenCalledWith("a b.txt", target);
    expect(f.store.discardChangesBatch).not.toHaveBeenCalled();

    const refused = one(left);
    refused.ask.mockResolvedValue(false);
    await refused.run();
    expect(refused.store.discardChanges).not.toHaveBeenCalled();
  });

  it("asks nothing for a file with nothing to discard, without a repository, or when the list fails", async () => {
    const clean = one({ ...plan, files: [] });
    await clean.run();
    expect(clean.say).toHaveBeenCalledWith({ kind: "info", message: "Nothing to discard in a b.txt." });
    const none = one();
    none.store.captureTarget.mockReturnValue(null);
    await none.run();
    const failed = one();
    failed.store.previewDiscard.mockRejectedValue(new Error("index is locked"));
    await failed.run();
    expect(failed.store.setError).toHaveBeenCalledWith(expect.stringContaining("index is locked"));
    for (const f of [clean, none, failed]) {
      expect(f.ask).not.toHaveBeenCalled();
      expect(f.store.discardChangesBatch).not.toHaveBeenCalled();
    }
  });
});
