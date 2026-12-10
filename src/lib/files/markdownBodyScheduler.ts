/**
 * Debounced render scheduler for `MarkdownBody.svelte`.
 *
 * Keeps the last rendered HTML visible while a newer `cmd_markdown_render`
 * request runs (clearing only when `source` becomes empty), batches live
 * streaming token updates inside a 135 ms window, and flushes immediately
 * when `streaming` turns false.
 */
import type { RenderedMarkdown } from "./markdevRender";

/** Coalescing window (ms) for live streaming Markdown updates (120–150 ms). */
export const STREAMING_DEBOUNCE_MS = 135;

export interface MarkdownBodySchedulerOptions {
  render: (markdown: string) => Promise<RenderedMarkdown>;
  onHtml: (html: string) => void;
  /** Receives the full result of each committed render (e.g. for `omittedBytes`). */
  onRendered?: (rendered: RenderedMarkdown) => void;
  onError: (err: unknown) => void;
  onClearError: () => void;
  debounceMs?: number;
}

export interface MarkdownBodyScheduler {
  update: (source: string | null | undefined, streaming: boolean) => void;
  destroy: () => void;
}

/**
 * Creates a stateful render scheduler for a single `MarkdownBody` instance.
 *
 * Uses a monotonic sequence token so out-of-order IPC responses never
 * overwrite newer renders, and a non-starving coalescing timer while
 * `streaming` is true so continuous token streams still paint every
 * `debounceMs` instead of waiting until streaming stops.
 */
export function createMarkdownBodyScheduler(
  options: MarkdownBodySchedulerOptions,
): MarkdownBodyScheduler {
  const debounceMs = options.debounceMs ?? STREAMING_DEBOUNCE_MS;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let destroyed = false;
  let requestSeq = 0;
  let latestText = "";
  let renderedText = "";
  let hasRenderedHtml = false;
  let hasError = false;

  function clearTimer(): void {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  }

  function runRender(text: string): void {
    if (destroyed) return;
    if (!text) {
      requestSeq += 1;
      renderedText = "";
      hasRenderedHtml = false;
      hasError = false;
      options.onClearError();
      options.onHtml("");
      return;
    }
    if (text === renderedText && hasRenderedHtml && !hasError) {
      return;
    }
    const seq = ++requestSeq;
    void options
      .render(text)
      .then((rendered) => {
        if (destroyed || seq !== requestSeq) return;
        renderedText = text;
        hasRenderedHtml = true;
        hasError = false;
        options.onClearError();
        options.onHtml(rendered.html);
        options.onRendered?.(rendered);
      })
      .catch((err: unknown) => {
        if (destroyed || seq !== requestSeq) return;
        hasError = true;
        options.onError(err);
      });
  }

  return {
    update(source: string | null | undefined, streaming: boolean): void {
      if (destroyed) return;
      const text = source ?? "";
      latestText = text;

      if (!text) {
        clearTimer();
        runRender("");
        return;
      }

      if (!streaming) {
        clearTimer();
        runRender(text);
        return;
      }

      if (timer === null) {
        timer = setTimeout(() => {
          timer = null;
          runRender(latestText);
        }, debounceMs);
      }
    },

    destroy(): void {
      destroyed = true;
      requestSeq += 1;
      clearTimer();
    },
  };
}
