import { useEffect, useState } from "react";
import { StyleSheet, Text, View } from "react-native";
import type { ConnectionState } from "../client/ControlPlaneClient";
import { spacing } from "../theme/tokens";
import { formatLastSynced, getOfflineStripLabel } from "./offlineStatusFormatting";

export interface OfflineStatusStripProps {
  readonly connectionState: ConnectionState;
  readonly lastSyncedAtMs: number | null;
}

/**
 * Compact edge-to-edge amber offline strip rendered at the top of inbox, session,
 * and approval screens whenever the encrypted relay tunnel is not connected.
 */
export function OfflineStatusStrip({
  connectionState,
  lastSyncedAtMs,
}: OfflineStatusStripProps) {
  const [nowMs, setNowMs] = useState(() => Date.now());
  const isOffline = connectionState !== "connected";

  useEffect(() => {
    if (!isOffline) {
      return;
    }
    setNowMs(Date.now());
    const id = setInterval(() => setNowMs(Date.now()), 15_000);
    return () => clearInterval(id);
  }, [isOffline, lastSyncedAtMs]);

  if (!isOffline) {
    return null;
  }

  return (
    <View style={styles.strip} accessibilityRole="alert">
      <Text style={styles.statusText}>{getOfflineStripLabel(connectionState)}</Text>
      <Text style={styles.syncedText}>{formatLastSynced(lastSyncedAtMs, nowMs)}</Text>
    </View>
  );
}

const styles = StyleSheet.create({
  strip: {
    width: "100%",
    backgroundColor: "rgba(255, 177, 71, 0.10)",
    borderTopWidth: 1,
    borderBottomWidth: 1,
    borderColor: "rgba(255, 177, 71, 0.25)",
    paddingHorizontal: spacing.lg,
    paddingVertical: 6,
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.sm,
  },
  statusText: {
    color: "#FFB95F",
    fontSize: 12,
    fontWeight: "500",
  },
  syncedText: {
    color: "rgba(255, 185, 95, 0.80)",
    fontSize: 12,
    fontWeight: "500",
  },
});
