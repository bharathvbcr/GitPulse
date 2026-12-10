import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RenderedMarkdown } from "./markdevRender";
import { createMarkdownBodyController, STREAMING_THROTTLE_MS } from "./markdownBodyController";

function rendered(html: string): RenderedMarkdown {
  return { html, headings: [], frontmatter: [], omittedBytes: 0 };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

describe("createMarkdownBodyController", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-01-01T00:00:00.000Z"));
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("retains previous bodyHtml while a new update resolves and clears only when source becomes empty", async () => {
    const first = deferred<RenderedMarkdown>();
    const second = deferred<RenderedMarkdown>();
    const render = vi
      .fn<(markdown: string) => Promise<RenderedMarkdown>>()
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);

    let html = "";
    let error: string | null = null;
    const controller = createMarkdownBodyController({
      render,
      formatError: (e) => String(e),
      onHtml: (next) => { html = next; },
      onError: (next) => { error = next; },
    });

    controller.update("# First", false);
    first.resolve(rendered("<h1>First</h1>"));
    await flushMicrotasks();
    expect(html).toBe("<h1>First</h1>");
    expect(error).toBeNull();

    // Updating source keeps previous HTML visible until the new render resolves.
    controller.update("# Second", false);
    expect(html).toBe("<h1>First</h1>");

    second.resolve(rendered("<h1>Second</h1>"));
    await flushMicrotasks();
    expect(html).toBe("<h1>Second</h1>");

    // Empty source clears rendered HTML immediately.
    controller.update("", false);
    expect(html).toBe("");
    expect(error).toBeNull();
  });

  it("ignores stale responses when an earlier request resolves or rejects out of order", async () => {
    const slow = deferred<RenderedMarkdown>();
    const fast = deferred<RenderedMarkdown>();
    const render = vi
      .fn<(markdown: string) => Promise<RenderedMarkdown>>()
      .mockReturnValueOnce(slow.promise)
      .mockReturnValueOnce(fast.promise);

    let html = "";
    let error: string | null = null;
    const controller = createMarkdownBodyController({
      render,
      formatError: (e) => String(e),
      onHtml: (next) => { html = next; },
      onError: (next) => { error = next; },
    });

    controller.update("first", false);
    controller.update("second", false);

    fast.resolve(rendered("<p>second</p>"));
    await flushMicrotasks();
    expect(html).toBe("<p>second</p>");

    // Late resolution of the superseded request must not overwrite newer HTML.
    slow.resolve(rendered("<p>first</p>"));
    await flushMicrotasks();
    expect(html).toBe("<p>second</p>");
    expect(error).toBeNull();

    // Late rejection of a superseded request must not surface an error either.
    const slowErr = deferred<RenderedMarkdown>();
    const latest = deferred<RenderedMarkdown>();
    render.mockReturnValueOnce(slowErr.promise).mockReturnValueOnce(latest.promise);

    controller.update("third", false);
    controller.update("fourth", false);
    latest.resolve(rendered("<p>fourth</p>"));
    await flushMicrotasks();

    slowErr.reject(new Error("stale failure"));
    await flushMicrotasks();
    expect(html).toBe("<p>fourth</p>");
    expect(error).toBeNull();
  });

  it("throttles streaming updates on a trailing 120ms cadence and flushes immediately when streaming ends", async () => {
    const render = vi.fn(async (text: string) => rendered(`<p>${text}</p>`));
    let html = "";
    const controller = createMarkdownBodyController({
      render,
      formatError: (e) => String(e),
      onHtml: (next) => { html = next; },
      onError: () => {},
    });

    expect(STREAMING_THROTTLE_MS).toBe(120);

    // First token dispatches immediately.
    controller.update("Hello", true);
    await flushMicrotasks();
    expect(render).toHaveBeenCalledTimes(1);
    expect(render).toHaveBeenLastCalledWith("Hello");
    expect(html).toBe("<p>Hello</p>");

    // Rapid tokens within 120ms coalesce into one trailing dispatch without starving.
    vi.advanceTimersByTime(30);
    controller.update("Hello, ", true);
    vi.advanceTimersByTime(30);
    controller.update("Hello, world", true);
    vi.advanceTimersByTime(30);
    controller.update("Hello, world!", true);
    expect(render).toHaveBeenCalledTimes(1);
    expect(html).toBe("<p>Hello</p>");

    // At 120ms from the first dispatch, the trailing update fires with the latest text.
    vi.advanceTimersByTime(30);
    await flushMicrotasks();
    expect(render).toHaveBeenCalledTimes(2);
    expect(render).toHaveBeenLastCalledWith("Hello, world!");
    expect(html).toBe("<p>Hello, world!</p>");

    // Another token schedules a trailing timer, then streaming=false flushes immediately.
    vi.advanceTimersByTime(20);
    controller.update("Hello, world! Done", true);
    expect(render).toHaveBeenCalledTimes(2);

    controller.update("Hello, world! Done.", false);
    await flushMicrotasks();
    expect(render).toHaveBeenCalledTimes(3);
    expect(render).toHaveBeenLastCalledWith("Hello, world! Done.");
    expect(html).toBe("<p>Hello, world! Done.</p>");

    // Advancing past the old window must not trigger a duplicate render.
    vi.advanceTimersByTime(200);
    await flushMicrotasks();
    expect(render).toHaveBeenCalledTimes(3);
  });

  it("reports IPC errors fail-closed and stops updating after dispose", async () => {
    const pending = deferred<RenderedMarkdown>();
    const render = vi
      .fn<(markdown: string) => Promise<RenderedMarkdown>>()
      .mockRejectedValueOnce(new Error("ipc offline"))
      .mockReturnValueOnce(pending.promise);

    let html = "";
    let error: string | null = null;
    const controller = createMarkdownBodyController({
      render,
      formatError: (e) => (e instanceof Error ? e.message : String(e)),
      onHtml: (next) => { html = next; },
      onError: (next) => { error = next; },
    });

    controller.update("**broken**", false);
    await flushMicrotasks();
    expect(error).toBe("ipc offline");

    controller.update("after", false);
    controller.dispose();
    pending.resolve(rendered("<p>after</p>"));
    await flushMicrotasks();
    expect(html).toBe("");
  });
});
