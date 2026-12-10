import { useEffect, useState } from "react";

/**
 * Shared interval clock hook for live countdowns and relative sync age labels.
 * Only schedules an interval while `enabled` is true and always cleans up on unmount,
 * avoiding unnecessary re-renders on screens without active countdowns.
 */
export function useNowTick(enabled: boolean = true, intervalMs: number = 1000): number {
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  useEffect(() => {
    if (!enabled) {
      return;
    }
    setNowMs(Date.now());
    const id = setInterval(() => {
      setNowMs(Date.now());
    }, intervalMs);
    return () => {
      clearInterval(id);
    };
  }, [enabled, intervalMs]);

  return nowMs;
}
