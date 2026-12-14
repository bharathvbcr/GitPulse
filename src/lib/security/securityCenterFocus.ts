import { get, writable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import type { SecuritySectionId } from "./policyEngine";

export interface SecurityCenterFocusRequest {
  section?: SecuritySectionId;
  spaceId?: string | null;
  seq: number;
}

let nextSeq = 1;

export const securityCenterFocusRequest = writable<SecurityCenterFocusRequest | null>(null);

export function requestSecurityCenterFocus(options?: {
  section?: SecuritySectionId;
  spaceId?: string | null;
  openSurface?: boolean;
}): void {
  securityCenterFocusRequest.set({
    section: options?.section,
    spaceId: options?.spaceId ?? null,
    seq: nextSeq++,
  });
  if (options?.openSurface !== false) {
    interfaceStore.setAgentsOpen(true);
  }
}

export function takeSecurityCenterFocus(): SecurityCenterFocusRequest | null {
  const current = get(securityCenterFocusRequest);
  if (current) {
    securityCenterFocusRequest.set(null);
  }
  return current;
}
