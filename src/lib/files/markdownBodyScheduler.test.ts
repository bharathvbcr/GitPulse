import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  STREAMING_DEBOUNCE_MS,
  createMarkdownBodyScheduler,
} from "./markdownBodyScheduler";
import type { RenderedMarkdown } from "./markdevRender";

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

describe("createMarkdownBodyScheduler", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("renders immediately when not streaming and keeps previous HTML while re-rendering", async () => {
    const first = deferred<RenderedMarkdown>();
    const second = deferred<RenderedMarkdown>();
    const render = vi
      .fn<(md: string) => Promise<RenderedMarkdown>>()
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    const htmlUpdates: string[] = [];
    const errors: unknown[] = [];

    const scheduler = createMarkdownBodyScheduler({
      render,
      onHtml: (html) => htmlUpdates.push(html),
      onError: (err) => errors.push(err),
      onClearError: () => {},
    });

    scheduler.update("# First", false);
    expect(render).toHaveBeenCalledTimes(1);
    expect(render).toHaveBeenCalledWith("# First");

    first.resolve(rendered("<h1>First</h1>"));
    await Promise.resolve();
    expect(htmlUpdates).toEqual(["<h1>First</h1>"]);

    // Updating source must NOT clear bodyHtml while the newer render runs.
    scheduler.update("# Second", false);
    expect(render).toHaveBeenCalledTimes(2);
    expect(htmlUpdates).toEqual(["<h1>First</h1>"]);

    second.resolve(rendered("<h1>Second</h1>"));
    await Promise.resolve();
    expect(htmlUpdates).toEqual(["<h1>First</h1>", "<h1>Second</h1>"]);
    expect(errors).toEqual([]);
    scheduler.destroy();
  });

  it("clears HTML only when source becomes empty", async () => {
    const render = vi
      .fn<(md: string) => Promise<RenderedMarkdown>>()
      .mockResolvedValue(rendered("<p>Hi</p>"));
    const htmlUpdates: string[] = [];

    const scheduler = createMarkdownBodyScheduler({
      render,
      onHtml: (html) => htmlUpdates.push(html),
      onError: () => {},
      onClearError: () => {},
    });

    scheduler.update("Hi", false);
    await Promise.resolve();
    expect(htmlUpdates).toEqual(["<p>Hi</p>"]);

    scheduler.update("", false);
    expect(htmlUpdates).toEqual(["<p>Hi</p>", ""]);

    scheduler.update(null, false);
    expect(htmlUpdates).toEqual(["<p>Hi</p>", "", ""]);
    scheduler.destroy();
  });

  it("batches streaming updates within the debounce window and flushes immediately when streaming ends", async () => {
    const render = vi
      .fn<(md: string) => Promise<RenderedMarkdown>>()
      .mockImplementation(async (md) => rendered(`<p>${md}</p>`));
    const htmlUpdates: string[] = [];

    const scheduler = createMarkdownBodyScheduler({
      render,
      onHtml: (html) => htmlUpdates.push(html),
      onError: () => {},
      onClearError: () => {},
    });

    // Rapid streaming chunks inside the debounce window batch into a single IPC call.
    scheduler.update("H", true);
    vi.advanceTimersByTime(30);
    scheduler.update("He", true);
    vi.advanceTimersByTime(30);
    scheduler.update("Hello", true);
    expect(render).not.toHaveBeenCalled();

    vi.advanceTimersByTime(STREAMING_DEBOUNCE_MS);
    await Promise.resolve();
    expect(render).toHaveBeenCalledTimes(1);
    expect(render).toHaveBeenCalledWith("Hello");
    expect(htmlUpdates).toEqual(["<p>Hello</p>"]);

    // Subsequent streaming chunks schedule a new window without flashing empty HTML.
    scheduler.update("Hello, ", true);
    vi.advanceTimersByTime(40);
    scheduler.update("Hello, world!", true);
    expect(render).toHaveBeenCalledTimes(1);
    expect(htmlUpdates).toEqual(["<p>Hello</p>"]);

    // Ending streaming flushes immediately without waiting for the debounce timer.
    scheduler.update("Hello, world!", false);
    await Promise.resolve();
    expect(render).toHaveBeenCalledTimes(2);
    expect(render).toHaveBeenLastCalledWith("Hello, world!");
    expect(htmlUpdates).toEqual(["<p>Hello</p>", "<p>Hello, world!</p>"]);

    // Duplicate final update with identical text does not issue a redundant render.
    scheduler.update("Hello, world!", false);
    await Promise.resolve();
    expect(render).toHaveBeenCalledTimes(2);

    scheduler.destroy();
  });

  it("ignores stale out-of-order responses and cancels pending timers on destroy", async () => {
    const slow = deferred<RenderedMarkdown>();
    const fast = deferred<RenderedMarkdown>();
    const render = vi
      .fn<(md: string) => Promise<RenderedMarkdown>>()
      .mockReturnValueOnce(slow.promise)
      .mockReturnValueOnce(fast.promise);
    const htmlUpdates: string[] = [];

    const scheduler = createMarkdownBodyScheduler({
      render,
      onHtml: (html) => htmlUpdates.push(html),
      onError: () => {},
      onClearError: () => {},
    });

    scheduler.update("first", false);
    scheduler.update("second", false);

    fast.resolve(rendered("<p>second</p>"));
    await Promise.resolve();
    expect(htmlUpdates).toEqual(["<p>second</p>"]);

    slow.resolve(rendered("<p>first</p>"));
    await Promise.resolve();
    expect(htmlUpdates).toEqual(["<p>second</p>"]);

    // Pending streaming timer must not fire after destroy().
    scheduler.update("third", true);
    scheduler.destroy();
    vi.advanceTimersByTime(STREAMING_DEBOUNCE_MS * 2);
    await Promise.resolve();
    expect(render).toHaveBeenCalledTimes(2);
  });

  it("reports render errors and clears them on subsequent successful render", async () => {
    const render = vi
      .fn<(md: string) => Promise<RenderedMarkdown>>()
      .mockRejectedValueOnce(new Error("ipc failed"))
      .mockResolvedValueOnce(rendered("<p>ok</p>"));
    const errors: unknown[] = [];
    let clearedCount = 0;
    const htmlUpdates: string[] = [];

    const scheduler = createMarkdownBodyScheduler({
      render,
      onHtml: (html) => htmlUpdates.push(html),
      onError: (err) => errors.push(err),
      onClearError: () => {
        clearedCount += 1;
      },
    });

    scheduler.update("broken", false);
    await Promise.resolve();
    await Promise.resolve();
    expect(errors).toHaveLength(1);

    // Retrying the same text after an error must re-run render rather than skipping.
    scheduler.update("broken", false);
    await Promise.resolve();
    expect(render).toHaveBeenCalledTimes(2);
    expect(clearedCount).toBe(1);
    expect(htmlUpdates).toEqual(["<p>ok</p>"]);
    scheduler.destroy();
  });
});
