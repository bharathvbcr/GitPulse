import { StyleSheet, Text, View } from "react-native";
import type { BlastRadiusSummary } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";
import { MonoText } from "../ui";

export function BlastRadiusCard({ summary }: { summary: BlastRadiusSummary }) {
  return (
    <View style={styles.card}>
      <Text style={styles.title}>DevMap Blast Radius</Text>
      <View style={styles.symbolPill}>
        <MonoText style={styles.symbol} numberOfLines={2}>
          {summary.target_symbol}
        </MonoText>
      </View>

      <View style={styles.statsRow}>
        <MonoText style={styles.stat}>
          Callers: <MonoText style={styles.statVal}>{summary.direct_callers}</MonoText>
        </MonoText>
        <MonoText style={styles.stat}>
          Files: <MonoText style={styles.statVal}>{summary.impacted_files.length}</MonoText>
        </MonoText>
        <MonoText style={styles.stat}>
          Tests: <MonoText style={styles.statVal}>{summary.affected_tests.length}</MonoText>
        </MonoText>
      </View>

      {(summary.unattributed_count > 0 || summary.walk_incomplete || summary.truncated) && (
        <View style={styles.warningBox}>
          <Text style={styles.warningText}>
            Lower-bound impact:{" "}
            {[
              summary.unattributed_count > 0
                ? `${summary.unattributed_count} unattributed lines`
                : null,
              summary.walk_incomplete ? "walk_incomplete" : null,
              summary.truncated ? "truncated" : null,
            ]
              .filter(Boolean)
              .join(" • ")}
          </Text>
        </View>
      )}

      {summary.impacted_files.slice(0, 6).map((file) => (
        <MonoText
          key={file}
          style={styles.fileRow}
          numberOfLines={1}
          ellipsizeMode="middle"
        >
          • {file}
        </MonoText>
      ))}
    </View>
  );
}

const styles = StyleSheet.create({
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  title: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    letterSpacing: 0.4,
  },
  symbolPill: {
    alignSelf: "flex-start",
    maxWidth: "100%",
    marginTop: spacing.sm,
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  symbol: {
    fontSize: 13,
    fontWeight: "700",
    color: colors.accent,
    flexShrink: 1,
  },
  statsRow: {
    flexDirection: "row",
    flexWrap: "wrap",
    columnGap: spacing.lg,
    rowGap: spacing.xs,
    marginTop: spacing.md,
    marginBottom: spacing.xs,
  },
  stat: {
    fontSize: 12,
    color: colors.textMuted,
  },
  statVal: {
    color: colors.text,
    fontWeight: "700",
  },
  warningBox: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
    borderWidth: 1,
    borderRadius: radii.sm,
    padding: spacing.sm,
    marginTop: spacing.sm,
    marginBottom: spacing.xs,
  },
  warningText: {
    fontSize: 12,
    color: colors.warning,
    fontWeight: "600",
  },
  fileRow: {
    fontSize: 11,
    color: colors.textMuted,
    marginTop: 2,
    flexShrink: 1,
  },
});
