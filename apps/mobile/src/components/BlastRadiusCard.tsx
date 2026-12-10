import { Pressable, StyleSheet, Text, View } from "react-native";
import type { BlastRadiusSummary } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";

export interface BlastRadiusCardProps {
  readonly summary?: BlastRadiusSummary;
  readonly loading?: boolean;
  readonly unavailableReason?: string;
  readonly onRefresh?: () => void;
}

export function BlastRadiusCard({
  summary,
  loading = false,
  unavailableReason,
  onRefresh,
}: BlastRadiusCardProps) {
  return (
    <View style={styles.card}>
      <View style={styles.headerRow}>
        <Text style={styles.title}>DevMap Blast Radius</Text>
        {onRefresh && (
          <Pressable style={styles.refreshBtn} onPress={onRefresh} disabled={loading}>
            <Text style={styles.refreshText}>{loading ? "Loading…" : "Refresh"}</Text>
          </Pressable>
        )}
      </View>

      {loading && !summary ? (
        <Text style={styles.muted}>Computing blast radius on host…</Text>
      ) : !summary ? (
        <Text style={styles.muted}>
          {unavailableReason ?? "Blast-radius analysis is unavailable for this session."}
        </Text>
      ) : (
        <>
          <Text style={styles.summaryText}>{summary.summary_text}</Text>

          <View style={styles.statsRow}>
            <Text style={styles.stat}>
              Targets: <Text style={styles.statVal}>{summary.target_files.length}</Text>
            </Text>
            <Text style={styles.stat}>
              Impacted: <Text style={styles.statVal}>{summary.impacted_count}</Text>
            </Text>
            <Text style={styles.stat}>
              High Risk: <Text style={styles.statVal}>{summary.high_risk_files.length}</Text>
            </Text>
          </View>

          {summary.high_risk_files.length > 0 && (
            <View style={styles.warningBox}>
              <Text style={styles.warningText}>
                High-risk impacted files: {summary.high_risk_files.slice(0, 4).join(", ")}
                {summary.high_risk_files.length > 4
                  ? ` (+${summary.high_risk_files.length - 4} more)`
                  : ""}
              </Text>
            </View>
          )}

          {summary.impacted_files.slice(0, 6).map((file) => (
            <Text key={file} style={styles.fileRow} numberOfLines={1}>
              • {file}
            </Text>
          ))}
        </>
      )}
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
  headerRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    marginBottom: spacing.xs,
  },
  title: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.accent,
    textTransform: "uppercase",
    letterSpacing: 0.4,
  },
  refreshBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 3,
  },
  refreshText: {
    fontSize: 11,
    fontWeight: "700",
    color: colors.text,
  },
  muted: {
    fontSize: 12,
    color: colors.textMuted,
    lineHeight: 17,
  },
  summaryText: {
    marginTop: 2,
    fontSize: 13,
    fontWeight: "600",
    color: colors.text,
  },
  statsRow: {
    flexDirection: "row",
    gap: spacing.lg,
    marginTop: spacing.sm,
    marginBottom: spacing.sm,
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
    marginBottom: spacing.sm,
  },
  warningText: {
    fontSize: 12,
    color: colors.warning,
    fontWeight: "600",
  },
  fileRow: {
    fontFamily: "Courier",
    fontSize: 11,
    color: colors.textMuted,
    marginTop: 2,
  },
});
