// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * One pending "open Health on this tab", handed from a control elsewhere in the
 * app to the Health panel, which mounts lazily and so cannot be called directly.
 * Without it, a control about host load would open whichever tab was last used.
 */

import { get, writable } from "svelte/store";
import type { HealthDomainId } from "./sections";

const pending = writable<HealthDomainId | null>(null);

export const healthDomainRequest = { subscribe: pending.subscribe };

/** Records the tab to show, replacing an older request. */
export function requestHealthDomain(domain: HealthDomainId): void {
  pending.set(domain);
}

/** Takes the request, so a later visit to Health keeps the tab chosen there. */
export function takeHealthDomainRequest(): HealthDomainId | null {
  const domain = get(pending);
  if (domain !== null) pending.set(null);
  return domain;
}
