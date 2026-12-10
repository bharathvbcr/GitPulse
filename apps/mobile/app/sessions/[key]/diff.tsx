import { StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import { DiffHunkList } from "@/components/DiffHunkList";
import { summarizeDiffFiles } from "@/diff/mobileDiff";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, spacing } from "@/theme/tokens";
import { Button, MonoText, ScreenLayout } from "@/ui";

/**
 * Dedicated full-screen diff viewer route.
 * Mounts `DiffHunkList` at `flex: 1` with zero parent `ScrollView` to eliminate
 * nested scroll conflicts on iOS and Android.
 */
export default function SessionFullScreenDiffScreen() {
  const { key } = useLocalSearchParams<{ key: string }>();
  const router = useRouter();
  const { state } = useControlPlane();

  const decodedKey = key ? decodeURIComponent(key) : "";
  const session = state.sessions.find((s) => s.session_key === decodedKey);

  if (!session) {
    return (
      <ScreenLayout scroll={false} keyboardAvoiding={false} style={styles.emptyWrap}>
        <Text style={styles.emptyTitle}>Session Not Found</Text>
        <Text style={styles.emptyBody}>Session `{decodedKey}` is no longer active.</Text>
        <Button
          variant="secondary"
          fullWidth
          label="Return to Session"
          onPress={() => router.back()}
          style={styles.backBtn}
        />
      </ScreenLayout>
    );
  }

  const files = session.diff_files ?? [];
  const summary = summarizeDiffFiles(files);
  const fileLabel = summary.fileCount === 1 ? "1 file" : `${summary.fileCount} files`;

  return (
    <ScreenLayout scroll={false} keyboardAvoiding={false} edges={["left", "right"]}>
      <View style={styles.headerBar}>
        <View style={styles.headerMeta}>
          <Text style={styles.repoLabel} numberOfLines={1}>
            {session.repo_label}
          </Text>
          <MonoText style={styles.branchText} numberOfLines={1} ellipsizeMode="middle">
            {session.branch ?? "detached"}
          </MonoText>
        </View>
        <View style={styles.statsWrap}>
          <MonoText style={styles.fileCount}>{fileLabel}</MonoText>
          <MonoText style={styles.deltaWrap}>
            <MonoText style={styles.additions}>+{summary.totalAdditions}</MonoText>
            <MonoText style={styles.separator}> / </MonoText>
            <MonoText style={styles.deletions}>-{summary.totalDeletions}</MonoText>
          </MonoText>
        </View>
      </View>

      <DiffHunkList files={files} />
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
  emptyWrap: {
    justifyContent: "center",
    padding: spacing.xl,
  },
  emptyTitle: {
    color: colors.text,
    fontSize: 18,
    fontWeight: "800",
  },
  emptyBody: {
    color: colors.textMuted,
    fontSize: 13,
    marginTop: 6,
  },
  backBtn: {
    marginTop: spacing.lg,
  },
  headerBar: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    flexWrap: "wrap",
    gap: spacing.sm,
    paddingHorizontal: spacing.lg,
    paddingVertical: spacing.sm,
    backgroundColor: colors.surface,
    borderBottomWidth: 1,
    borderBottomColor: colors.border,
  },
  headerMeta: {
    flexShrink: 1,
    gap: 2,
  },
  repoLabel: {
    color: colors.text,
    fontSize: 14,
    fontWeight: "800",
  },
  branchText: {
    color: colors.textMuted,
    fontSize: 11,
  },
  statsWrap: {
    flexDirection: "row",
    alignItems: "center",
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
});
