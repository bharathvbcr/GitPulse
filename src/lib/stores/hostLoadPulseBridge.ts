import { writable, type Readable } from "svelte/store";
import type { HostLoadPulse } from "./hostLoadStore";

const pulse = writable<HostLoadPulse | null>(null);
let stopSource: (() => void) | null = null;

/**
 * Lightweight startup-safe mirror of `hostLoadPulse`.
 *
 * `hostLoadStore` connects its live readable here as soon as it is loaded
 * (either lazily at runtime or eagerly in unit/SSR tests), keeping the full
 * host-load sampler out of the startup bundle while preserving synchronous
 * reads whenever `hostLoadStore` is already in memory.
 */
export const hostLoadPulseBridge: Readable<HostLoadPulse | null> = {
  subscribe: pulse.subscribe,
};

export function connectHostLoadPulse(source: Readable<HostLoadPulse | null>): void {
  stopSource?.();
  stopSource = source.subscribe((value) => {
    pulse.set(value);
  });
}
