import { describe, expect, it, vi } from "vitest";
import { runBatchDiscard, type DiscardFlow } from "./discardFlow";
import type { DiscardPlan } from "./discardPreview";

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
