/**
 * Prop-driven open request helpers for `CommandPalette`.
 *
 * When `CommandPalette` is lazily mounted behind `LazyMount`, dispatching a
 * `gitpulse:palette` window event before the chunk finishes loading drops any
 * `initialQuery` because the palette has not registered its event listener yet.
 * Passing `initialQuery` alongside `openSignal` as props guarantees the first
 * mount consumes the requested query (e.g. `"@"` for branch checkout) and
 * resets it on subsequent plain opens.
 */

export function normalizePaletteInitialQuery(value: unknown): string {
  return typeof value === "string" ? value : "";
}

export function readPaletteInitialQueryFromEvent(event?: Event): string {
  const detail = (event as CustomEvent<{ initialQuery?: unknown }> | undefined)?.detail;
  return normalizePaletteInitialQuery(detail?.initialQuery);
}

export interface PaletteSignalConsumption {
  shouldOpen: boolean;
  servedSignal: number;
  initialQuery: string;
}

export function consumePaletteOpenSignal(
  openSignal: number,
  servedSignal: number,
  initialQuery?: string,
): PaletteSignalConsumption {
  if (openSignal > servedSignal) {
    return {
      shouldOpen: true,
      servedSignal: openSignal,
      initialQuery: normalizePaletteInitialQuery(initialQuery),
    };
  }
  return {
    shouldOpen: false,
    servedSignal,
    initialQuery: "",
  };
}
