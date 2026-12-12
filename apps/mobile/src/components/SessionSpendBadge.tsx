import { StyleSheet, Text, View } from "react-native";
import {
  formatNanoUsd,
  formatTokenCount,
  getBreakerBadge,
  totalSessionTokens,
} from "../protocol/spend";
import type { SessionSpendSnapshot } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";
import { MONO_FONT_FAMILY } from "../ui";

const TONE_STYLES = {
  success: { bg: colors.successBg, border: colors.success, fg: colors.success },
  warning: { bg: colors.warningBg, border: colors.warning, fg: colors.warning },
  danger: { bg: colors.dangerBg, border: colors.danger, fg: colors.danger },
  neutral: { bg: colors.surfaceElevated, border: colors.border, fg: colors.textMuted },
} as const;

/**
 * Compact spend, token total, and circuit-breaker status row rendered on Unified Inbox session cards.
 */
export function SessionSpendBadge({ spend }: { spend?: SessionSpendSnapshot }) {
  if (!spend) {
    return null;
  }

  const breaker = getBreakerBadge(spend);
  const palette = TONE_STYLES[breaker.tone];
  const totalTokens = totalSessionTokens(spend);

  return (
    <View style={styles.row}>
      <Text style={styles.metricText}>
        {formatNanoUsd(spend.cost_nano_usd)} • {formatTokenCount(totalTokens)} tok
        {spend.session_cap_nano_usd !== undefined
          ? ` / ${formatNanoUsd(spend.session_cap_nano_usd)}`
          : ""}
      </Text>
      <View
        style={[
          styles.pill,
          { backgroundColor: palette.bg, borderColor: palette.border },
        ]}
        accessibilityLabel={`${breaker.label}: ${breaker.detail}`}
      >
        <Text style={[styles.pillText, { color: palette.fg }]}>{breaker.shortLabel}</Text>
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  row: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    marginTop: spacing.sm,
    paddingTop: spacing.xs + 2,
    borderTopWidth: 1,
    borderTopColor: colors.border,
    gap: spacing.sm,
  },
  metricText: {
    color: colors.textMuted,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
    fontWeight: "600",
    flexShrink: 1,
  },
  pill: {
    borderWidth: 1,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.sm,
    paddingVertical: 2,
  },
  pillText: {
    fontSize: 10,
    fontWeight: "800",
    letterSpacing: 0.3,
  },
});
