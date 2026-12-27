// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The part of React Native's `AppState` this needs. */
export interface AppStateLike {
  /** React Native leaves this empty until the native side has reported. */
  readonly currentState: string | null | undefined;
  addEventListener(type: "change", listener: (state: string) => void): { remove(): void };
}

export interface LifecycleClient {
  connect(): void;
  disconnect(): void;
}

/**
 * Holds the tunnel open only while the app is in front.
 *
 * A phone freezes a background app with its socket half open: the desktop sees
 * a live device that never answers, and the app comes back to a dead link it
 * still calls connected. So it hangs up on the way out and dials again, with a
 * fresh snapshot, on the way in. Approvals reach a phone in the background as
 * push notifications, not through this tunnel.
 *
 * iOS reports "inactive" for a pulled-down shade or a Face ID prompt. That is
 * not leaving, and hanging up there would cut off every signed decision.
 */
export function bindConnectionToAppState(
  client: LifecycleClient,
  appState: AppStateLike,
): () => void {
  const apply = (state: string | null | undefined) => {
    if (state === "active") client.connect();
    else if (state === "background") client.disconnect();
  };
  const subscription = appState.addEventListener("change", apply);
  apply(appState.currentState);
  return () => {
    subscription.remove();
    client.disconnect();
  };
}
