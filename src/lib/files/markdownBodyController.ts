/**
 * Coordinates async Markdown rendering for `MarkdownBody.svelte`:
 * - Retains previously rendered HTML while a new render is in flight so
 *   updates never flash back to raw Markdown syntax; clears only when `source`
 *   becomes empty.
 * - Cancels stale in-flight requests using a monotonic generation counter so
 *   out-of-order IPC responses never overwrite newer output.
 * - Throttles live `streaming` updates on a trailing 120ms cadence and flushes
 *   immediately when streaming ends.
 */

import type { RenderedMarkdown } from "./markdevRender";

export const STREAMING_THROTTLE_MS = 120;

export interface MarkdownBodyControllerOptions {
  render: (markdown: string) => Promise<RenderedMarkdown>;
  formatError: (err: unknown) => string;
  onHtml: (html: string) => void;
  onError: (error: string | null) => void;
  throttleMs?: number;
  now?: () => number;
}

export interface MarkdownBodyController {
  update: (source: string | null | undefined, streaming: boolean) => void;
  dispose: () => void;
}

export function createMarkdownBodyController(
  options: MarkdownBodyControllerOptions,
): MarkdownBodyController {
  const throttleMs = options.throttleMs ?? STREAMING_THROTTLE_MS;
  const now = options.now ?? (() => Date.now());

  let disposed = false;
  let generation = 0;
  let lastDispatchAt = Number.NEGATIVE_INFINITY;
  let lastDispatchedText: string | null = null;
  let hasError = false;
  let pendingText: string | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;

  function clearTimer(): void {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    pendingText = null;
  }

  function dispatch(text: string): void {
    if (disposed) return;
    if (text === lastDispatchedText && !hasError) return;
    lastDispatchAt = now();
    lastDispatchedText = text;
    const requestId = ++generation;
    void options
      .render(text)
      .then((rendered) => {
        if (disposed || requestId !== generation) return;
        hasError = false;
        options.onError(null);
        options.onHtml(rendered.html);
      })
      .catch((err: unknown) => {
        if (disposed || requestId !== generation) return;
        // Fail closed: caller shows escaped source alongside the inline error.
        hasError = true;
        options.onError(options.formatError(err));
      });
  }

  function update(source: string | null | undefined, streaming: boolean): void {
    if (disposed) return;
    const text = source ?? "";
    if (!text) {
      clearTimer();
      generation += 1;
      lastDispatchedText = null;
      hasError = false;
      options.onError(null);
      options.onHtml("");
      return;
    }

    if (!streaming) {
      clearTimer();
      dispatch(text);
      return;
    }

    const elapsed = now() - lastDispatchAt;
    if (timer === null && elapsed >= throttleMs) {
      dispatch(text);
      return;
    }

    pendingText = text;
    if (timer === null) {
      const delay = Math.max(0, throttleMs - elapsed);
      timer = setTimeout(() => {
        timer = null;
        const next = pendingText;
        pendingText = null;
        if (next !== null && !disposed) {
          dispatch(next);
        }
      }, delay);
    }
  }

  function dispose(): void {
    disposed = true;
    clearTimer();
    generation += 1;
  }

  return { update, dispose };
}
