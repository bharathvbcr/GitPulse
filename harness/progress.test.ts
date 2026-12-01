import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flushProgress, reportProgress } from "./progress";

describe("page progress beats", () => {
  const sent: { url: string; body: string }[] = [];

  beforeEach(() => {
    vi.useFakeTimers();
    sent.length = 0;
    vi.stubGlobal("location", { href: "http://harness.test/terminal.html?report=/__gp_result/abc" });
    vi.stubGlobal("fetch", (url: string, init: { body: string }) => {
      sent.push({ url, body: init.body });
      return Promise.resolve(new Response("ok"));
    });
  });

  afterEach(async () => {
    await flushProgress();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("sends the newest beat at once when the verdict is about to be posted", async () => {
    reportProgress(1, "first");
    reportProgress(2, "second");
    await flushProgress();
    expect(sent).toEqual([{ url: "/__gp_progress/abc", body: JSON.stringify({ count: 2, name: "second" }) }]);
  });

  it("does not send the same beat again when its timer fires afterwards", async () => {
    reportProgress(3, "third");
    await flushProgress();
    await vi.advanceTimersByTimeAsync(5000);
    expect(sent).toHaveLength(1);
  });

  it("sends nothing when no check was recorded since the last beat", async () => {
    await flushProgress();
    expect(sent).toHaveLength(0);
  });

  it("settles even when the request is refused", async () => {
    vi.stubGlobal("fetch", () => Promise.reject(new Error("refused")));
    reportProgress(4, "fourth");
    await expect(flushProgress()).resolves.toBeUndefined();
  });
});
