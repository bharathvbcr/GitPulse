import { useEffect, useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";
import { getConnectionStatusCopy } from "./connectionStatusHelpers";

export { formatLastSyncedRelative, getConnectionStatusCopy } from "./connectionStatusHelpers";

/**
 * Shared stale-state & connection status banner rendered across all mobile screens
 * whenever `connectionState !== "connected"`.
 */
export function ConnectionStatusBanner() {
  const { state, reconnectNow } = useControlPlane();
  const [nowMs, setNowMs] = useState(() => Date.now());

  const isVisible = state.connectionState !== "connected";

  useEffect(() => {
    if (!isVisible) return;
    setNowMs(Date.now());
    const id = setInterval(() => setNowMs(Date.now()), 15_000);
    return () => clearInterval(id);
  }, [isVisible, state.lastSyncedAtMs]);

  const copy = getConnectionStatusCopy(state.connectionState, state.lastSyncedAtMs, nowMs);
  if (!copy) {
    return null;
  }

  const isDanger = copy.tone === "danger";

  return (
    <View
      accessibilityRole="alert"
      style={[styles.banner, isDanger ? styles.bannerDanger : styles.bannerWarning]}
    >
      <View style={styles.textCol}>
        <Text style={[styles.title, isDanger ? styles.titleDanger : styles.titleWarning]}>
          {copy.title}
        </Text>
        <Text style={styles.message}>{copy.message}</Text>
      </View>

      {copy.showReconnect && (
        <Pressable
          style={[styles.reconnectBtn, copy.reconnectDisabled && styles.reconnectBtnDisabled]}
          disabled={copy.reconnectDisabled}
          onPress={reconnectNow}
        >
          <Text style={styles.reconnectText}>{copy.reconnectLabel}</Text>
        </Pressable>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  banner: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.md,
    borderWidth: 1,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  bannerWarning: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
  },
  bannerDanger: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  textCol: {
    flex: 1,
  },
  title: {
    fontSize: 14,
    fontWeight: "800",
  },
  titleWarning: {
    color: colors.warning,
  },
  titleDanger: {
    color: colors.danger,
  },
  message: {
    color: colors.textMuted,
    fontSize: 12,
    lineHeight: 17,
    marginTop: 2,
  },
  reconnectBtn: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  reconnectBtnDisabled: {
    opacity: 0.55,
  },
  reconnectText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "700",
  },
});
