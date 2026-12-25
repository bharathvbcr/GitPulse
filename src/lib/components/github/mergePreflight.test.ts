// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { preflightForMerge, type MergeTarget } from "./mergePreflight";

const at = (headOid: string, number = 7): MergeTarget => ({ repoPath: "/repo", number, headOid });

describe("preflightForMerge", () => {
  it("refuses a head that arrived while the superseded preflight was read again", async () => {
    let shown = at("seen");
    const load = vi
      .fn<() => Promise<{ head: string } | null>>()
      // The in-place reload swaps the detail and cancels this read.
      .mockImplementationOnce(async () => {
        shown = at("pushed");
        return null;
      })
      .mockImplementation(async () => ({ head: "pushed" }));
    const result = await preflightForMerge({ current: () => shown, loaded: null, load, failed: () => false });
    expect(result).toMatchObject({ ok: false, reason: expect.stringContaining("changed while") });
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("refuses when the pull request itself was switched or unloaded during the wait", async () => {
    for (const next of [at("seen", 8), null]) {
      let shown: MergeTarget | null = at("seen");
      const load = async () => {
        shown = next;
        return { head: "seen" };
      };
      const result = await preflightForMerge({ current: () => shown, loaded: null, load, failed: () => false });
      expect(result.ok).toBe(false);
    }
  });

  it("asks again when superseded on the same head, and stops after the second time", async () => {
    const report = { head: "seen" };
    const once = vi.fn<() => Promise<typeof report | null>>().mockResolvedValueOnce(null).mockResolvedValue(report);
    expect(await preflightForMerge({ current: () => at("seen"), loaded: null, load: once, failed: () => false }))
      .toEqual({ ok: true, target: at("seen"), report });

    const never = vi.fn(async () => null);
    expect(await preflightForMerge({ current: () => at("seen"), loaded: null, load: never, failed: () => false }))
      .toMatchObject({ ok: false, reason: expect.stringContaining("still being refreshed") });
    expect(never).toHaveBeenCalledTimes(2);
  });

  it("uses a report that is already loaded, and lets a failed read through to the backend's own check", async () => {
    const load = vi.fn(async () => null);
    expect(await preflightForMerge({ current: () => at("seen"), loaded: { head: "seen" }, load, failed: () => false }))
      .toMatchObject({ ok: true, report: { head: "seen" } });
    expect(load).not.toHaveBeenCalled();
    expect(await preflightForMerge({ current: () => at("seen"), loaded: null, load, failed: () => true }))
      .toEqual({ ok: true, target: at("seen"), report: null });
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("is what the detail merges with: the head comes from the click, not from the live detail", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const merge = source.slice(source.indexOf("async function merge()"), source.indexOf("let activeTab ="));
    expect(merge).toContain("await preflightForMerge({");
    expect(merge).toContain("head_oid: target.headOid,");
    expect(merge).not.toContain("detail.head_oid,");
  });
});
