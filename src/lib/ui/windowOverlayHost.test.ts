import { describe, expect, it, vi } from "vitest";
import { claimWindowOverlayHost } from "./windowOverlayHost";

describe("claimWindowOverlayHost", () => {
  it("grants ownership in SSR when no document is available", () => {
    const first = claimWindowOverlayHost(null);
    const second = claimWindowOverlayHost(undefined);
    expect(first.isOwner()).toBe(true);
    expect(second.isOwner()).toBe(true);
    expect(() => first.release()).not.toThrow();
    expect(() => second.release()).not.toThrow();
  });

  it("allows at most one active overlay host per document and promotes the next on release", () => {
    const doc = {};
    const onSecondChange = vi.fn();
    const first = claimWindowOverlayHost(doc);
    const second = claimWindowOverlayHost(doc, onSecondChange);
    const third = claimWindowOverlayHost(doc);

    expect(first.isOwner()).toBe(true);
    expect(second.isOwner()).toBe(false);
    expect(third.isOwner()).toBe(false);

    // Releasing a non-owner does not disturb the active owner.
    third.release();
    expect(first.isOwner()).toBe(true);
    expect(onSecondChange).not.toHaveBeenCalled();

    // Releasing the owner promotes the next queued host.
    first.release();
    expect(first.isOwner()).toBe(false);
    expect(second.isOwner()).toBe(true);
    expect(onSecondChange).toHaveBeenCalledWith(true);

    // Release is idempotent.
    first.release();
    expect(second.isOwner()).toBe(true);

    second.release();
    expect(second.isOwner()).toBe(false);

    // A fresh host can claim the document once all prior claims are released.
    const fourth = claimWindowOverlayHost(doc);
    expect(fourth.isOwner()).toBe(true);
    fourth.release();
  });

  it("isolates ownership across distinct webview documents", () => {
    const mainDoc = {};
    const popoutDoc = {};
    const mainHost = claimWindowOverlayHost(mainDoc);
    const popoutHost = claimWindowOverlayHost(popoutDoc);

    expect(mainHost.isOwner()).toBe(true);
    expect(popoutHost.isOwner()).toBe(true);

    mainHost.release();
    popoutHost.release();
  });
});
