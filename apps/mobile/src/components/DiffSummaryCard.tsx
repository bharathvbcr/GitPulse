import { StyleSheet, Text, View } from "react-native";
import { summarizeDiffFiles } from "../diff/mobileDiff";
import type { DiffHunkFile } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";
import { Button, MonoText } from "../ui";

export interface DiffSummaryCardProps {
  readonly files: readonly DiffHunkFile[];
  readonly onOpenFullScreen: () => void;
}

/**
 * Compact diff summary card rendered inside Session Detail above `SteeringBar`.
 * Replaces the nested fixed-height `FlashList` and launches the dedicated full-screen diff route.
 */
export function DiffSummaryCard({ files, onOpenFullScreen }: DiffSummaryCardProps) {
  const summary = summarizeDiffFiles(files);
  const fileLabel = summary.fileCount === 1 ? "1 file changed" : `${summary.fileCount} files changed`;

  return (
    <View style={styles.card}>
      <View style={styles.headerRow}>
        <Text style={styles.sectionTitle}>Uncommitted Diff Hunks</Text>
        <View style={styles.statsWrap}>
          <MonoText style={styles.fileCount}>{fileLabel}</MonoText>
          <MonoText style={styles.deltaWrap}>
            <MonoText style={styles.additions}>+{summary.totalAdditions}</MonoText>
            <MonoText style={styles.separator}> / </MonoText>
            <MonoText style={styles.deletions}>-{summary.totalDeletions}</MonoText>
          </MonoText>
        </View>
      </View>

      {summary.fileCount === 0 ? (
        <View style={styles.emptyBox}>
          <Text style={styles.emptyText}>No uncommitted diff hunks in this session.</Text>
        </View>
      ) : (
        <View style={styles.fileList}>
          {summary.previewPaths.map((filePath, index) => (
            <View
              key={filePath}
              style={[styles.fileRow, index > 0 && styles.fileRowBorder]}
            >
              <MonoText style={styles.filePath} numberOfLines={1} ellipsizeMode="middle">
                {filePath}
              </MonoText>
            </View>
          ))}
          {summary.hiddenFileCount > 0 && (
            <View style={[styles.fileRow, styles.fileRowBorder]}>
              <MonoText style={styles.moreFiles}>
                +{summary.hiddenFileCount} more {summary.hiddenFileCount === 1 ? "file" : "files"}
              </MonoText>
            </View>
          )}
        </View>
      )}

      <Button
        variant="secondary"
        fullWidth
        label="Open Full-Screen Diff"
        disabled={summary.fileCount === 0}
        onPress={onOpenFullScreen}
        rightAccessory={<Text style={styles.chevron}>›</Text>}
      />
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
    gap: spacing.md,
  },
  headerRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    flexWrap: "wrap",
    gap: spacing.sm,
  },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
    flexShrink: 1,
  },
  statsWrap: {
    flexDirection: "row",
    alignItems: "center",
    flexWrap: "wrap",
    gap: spacing.sm,
    flexShrink: 0,
  },
  fileCount: {
    fontSize: 12,
    color: colors.textMuted,
  },
  deltaWrap: {
    fontSize: 12,
  },
  additions: {
    fontSize: 12,
    fontWeight: "700",
    color: colors.success,
  },
  separator: {
    fontSize: 12,
    color: colors.textMuted,
  },
  deletions: {
    fontSize: 12,
    fontWeight: "700",
    color: colors.dangerText,
  },
  emptyBox: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    padding: spacing.md,
  },
  emptyText: {
    color: colors.textMuted,
    fontSize: 13,
  },
  fileList: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    overflow: "hidden",
  },
  fileRow: {
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
  },
  fileRowBorder: {
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  filePath: {
    fontSize: 12,
    color: colors.text,
  },
  moreFiles: {
    fontSize: 12,
    color: colors.textMuted,
  },
  chevron: {
    color: colors.textMuted,
    fontSize: 20,
    fontWeight: "600",
    lineHeight: 22,
  },
});
