/**
 * Shared idle-window scheduler: waits at least `delayMs`, then defers `run`
 * into `requestIdleCallback` (bounded by `idleTimeoutMs`) when available, and
 * returns a cancel function that aborts both the timer and any pending idle
 * callback.
 */
export function scheduleWhenIdle(
  run: () => void,
  delayMs: number,
  idleTimeoutMs: number,
): () => void {
  let idleHandle: number | null = null;
  let cancelled = false;
  const timer = setTimeout(() => {
    if (cancelled) return;
    if (typeof requestIdleCallback === "function") {
      idleHandle = requestIdleCallback(
        () => {
          idleHandle = null;
          if (!cancelled) run();
        },
        { timeout: idleTimeoutMs },
      );
    } else {
      run();
    }
  }, delayMs);
  return () => {
    cancelled = true;
    clearTimeout(timer);
    if (idleHandle !== null && typeof cancelIdleCallback === "function") {
      cancelIdleCallback(idleHandle);
    }
  };
}
