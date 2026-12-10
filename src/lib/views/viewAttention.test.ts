import { describe, expect, it } from "vitest";
import { sectionAttention, viewAttention, type AttentionContext } from "./viewAttention";
import { sectionsFor } from "./viewRegistry";

const calm: AttentionContext = { conflictedCount: 0, verdictStatus: null };

describe("sectionAttention", () => {
  it("puts the conflict count on Overview, which leads with the conflict editor, and only there", () => {
    const ctx = { ...calm, conflictedCount: 3 };
    expect(sectionAttention("work", "overview", ctx)).toEqual({
      tone: "rose",
      count: 3,
      reason: "3 files still carry conflict markers",
    });
    expect(sectionAttention("work", "remote", ctx)).toBeNull();
    expect(sectionAttention("history", "overview", ctx)).toBeNull();
    // Resolve and Policy are retired; their ids are not sections anything is drawn for.
    expect(sectionAttention("work", "resolve", ctx)).toBeNull();
    expect(sectionAttention("work", "policy", ctx)).toBeNull();
  });

  it("agrees in number for a single file", () => {
    expect(sectionAttention("work", "overview", { ...calm, conflictedCount: 1 })?.reason)
      .toBe("1 file still carries conflict markers");
  });

  it("lets conflict markers outrank a blocked verdict", () => {
    expect(sectionAttention("work", "overview", { conflictedCount: 2, verdictStatus: "blocked" })?.count)
      .toBe(2);
  });

  it("marks Overview only for a blocked verdict", () => {
    expect(sectionAttention("work", "overview", { ...calm, verdictStatus: "blocked" }))
      .toEqual({ tone: "rose", count: null, reason: "Manvi blocked the last action" });
    for (const status of ["allowed", "warned", "unchecked", "degraded"] as const) {
      expect(sectionAttention("work", "overview", { ...calm, verdictStatus: status }), status).toBeNull();
    }
  });

  it("is silent when nothing needs the reader", () => {
    expect(sectionAttention("work", "overview", calm)).toBeNull();
  });
});

describe("viewAttention over the registry's live sections", () => {
  // The switcher passes the sections the registry offers, so attention keyed
  // to a section that was folded away is attention nobody sees. Resolve and
  // Policy folded into Overview: conflict markers must still raise Work's pill.
  const work = sectionsFor("work").map((s) => s.id);

  it("raises Work's pill for conflict markers", () => {
    expect(viewAttention("work", work, { ...calm, conflictedCount: 2 })).toEqual({
      tone: "rose",
      count: 2,
      reason: "2 files still carry conflict markers",
    });
  });

  it("names a section the registry still offers", () => {
    for (const ctx of [
      { ...calm, conflictedCount: 1 },
      { ...calm, verdictStatus: "blocked" as const },
    ]) {
      const owner = work.find((section) => sectionAttention("work", section, ctx));
      expect(owner, JSON.stringify(ctx)).toBe("overview");
    }
  });
});

describe("viewAttention", () => {
  it("lifts the first section's attention onto the view's pill", () => {
    const ctx = { conflictedCount: 2, verdictStatus: "blocked" as const };
    expect(viewAttention("work", ["overview", "remote"], ctx)?.count).toBe(2);
    expect(viewAttention("work", ["overview", "remote"], { ...ctx, conflictedCount: 0 })?.reason)
      .toBe("Manvi blocked the last action");
    expect(viewAttention("code", ["explorer", "map"], ctx)).toBeNull();
  });
});

describe("Mavi attention", () => {
  const base = { conflictedCount: 0, verdictStatus: null };
  it("counts threads waiting for an answer, and outranks a failure", () => {
    expect(viewAttention("mavi", [], { ...base, maviNeedsYou: 2, maviFailed: 1 })).toMatchObject({ tone: "amber", count: 2 });
  });
  it("shows a dot for an unseen failure, and nothing when all is quiet", () => {
    expect(viewAttention("mavi", [], { ...base, maviFailed: 1 })).toMatchObject({ tone: "rose", count: null });
    expect(viewAttention("mavi", [], base)).toBeNull();
  });
  it("never puts Mavi's attention on another view", () => {
    expect(viewAttention("code", ["explorer"], { ...base, maviNeedsYou: 3 })).toBeNull();
  });
  it("surfaces repository agent attention on the Mavi tab and combines with Mavi needs-you counts", () => {
    expect(viewAttention("mavi", [], { ...base, repoAgentAttention: 2 })).toMatchObject({
      tone: "amber",
      count: 2,
    });
    expect(viewAttention("mavi", [], { ...base, maviNeedsYou: 1, repoAgentAttention: 2 })).toMatchObject({
      tone: "amber",
      count: 3,
    });
  });
});
