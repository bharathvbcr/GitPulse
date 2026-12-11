import type { ConnectionState } from "../client/ControlPlaneClient";

export type AppLifecycleState = string;

export interface ForegroundResyncClient {
  getState(): { readonly connectionState: ConnectionState };
  connect(): void;
  requestInboxSnapshot(): void;
}

/**
 * Triggers reconnect or snapshot resync strictly when the mobile app transitions
 * back into the foreground (`"active"`). Leaves in-flight connections and revoked
 * devices untouched, and avoids background suspend timers.
 */
export function handleAppStateTransition(
  prevState: AppLifecycleState,
  nextState: AppLifecycleState,
  client: ForegroundResyncClient,
): "connect" | "resync" | "noop" {
  if (prevState === "active" || nextState !== "active") {
    return "noop";
  }
  const { connectionState } = client.getState();
  if (connectionState === "connected") {
    client.requestInboxSnapshot();
    return "resync";
  }
  if (connectionState === "disconnected") {
    client.connect();
    return "connect";
  }
  return "noop";
}
